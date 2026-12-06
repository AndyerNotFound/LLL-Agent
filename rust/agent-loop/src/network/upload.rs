use super::runtime::worker_stopped;
use super::{NetworkError, NetworkErrorKind, NetworkIoConfig, RequestLimits};
use bytes::Bytes;
use http_body::{Body, Frame};
use serde::Serialize;
use std::io::{self, Read, Write};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use tokio::sync::{mpsc, Semaphore};

type Encoder = dyn Fn(&mut dyn Write) -> io::Result<()> + Send + Sync;
type Reader = Box<dyn Read + Send>;

#[derive(Clone)]
pub(super) enum Upload {
    Json(Arc<Encoder>),
    Reader(Arc<Mutex<Option<Reader>>>),
}

impl Upload {
    pub(super) fn json<T: Serialize + Send + Sync + 'static>(value: T) -> Self {
        Self::Json(Arc::new(move |writer| {
            serde_json::to_writer(writer, &value).map_err(io::Error::other)
        }))
    }

    pub(super) fn reader(reader: impl Read + Send + 'static) -> Self {
        Self::Reader(Arc::new(Mutex::new(Some(Box::new(reader)))))
    }

    pub(super) fn can_reopen(&self) -> bool {
        matches!(self, Self::Json(_))
    }

    async fn start(
        &self,
        workers: &Arc<Semaphore>,
        io: &NetworkIoConfig,
        limits: &RequestLimits,
    ) -> Result<PreparedUpload, NetworkError> {
        let permit = workers
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| worker_stopped())?;
        let producer = match self {
            Self::Json(encode) => Producer::Json(encode.clone()),
            Self::Reader(reader) => Producer::Reader(
                reader
                    .lock()
                    .map_err(|_| request_body_error())?
                    .take()
                    .ok_or_else(request_body_error)?,
            ),
        };
        let (tx, rx) = mpsc::channel(1);
        let status = Arc::new(UploadStatus::default());
        let writer = ChunkWriter {
            status: status.clone(),
            sender: tx,
            chunk: Vec::new(),
            chunk_bytes: io.upload_buffer_bytes.min(limits.max_request_bytes),
            remaining: limits.max_request_bytes,
        };
        let _task = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            writer.produce(producer);
        });
        Ok(PreparedUpload {
            body: reqwest::Body::wrap(UploadBody {
                receiver: rx,
                ended: false,
                status: status.clone(),
            }),
            status: Some(status),
        })
    }
}

pub(super) async fn prepare(
    stream: Option<&Upload>,
    buffered: &[u8],
    workers: &Arc<Semaphore>,
    config: &super::NetworkConfig,
) -> Result<PreparedUpload, NetworkError> {
    if let Some(stream) = stream {
        return stream.start(workers, &config.io, &config.limits).await;
    }
    Ok(PreparedUpload {
        body: reqwest::Body::from(Bytes::copy_from_slice(buffered)),
        status: None,
    })
}

pub(super) struct PreparedUpload {
    pub(super) body: reqwest::Body,
    pub(super) status: Option<Arc<UploadStatus>>,
}

#[derive(Default)]
pub(super) struct UploadStatus {
    failure: OnceLock<UploadFailure>,
    complete: AtomicBool,
}

impl UploadStatus {
    pub(super) fn error(&self) -> Option<NetworkError> {
        self.failure.get().map(|failure| match failure {
            UploadFailure::TooLarge => too_large(),
            UploadFailure::Source => request_body_error(),
        })
    }

    pub(super) fn require_complete(&self) -> Result<(), NetworkError> {
        if self.complete.load(Ordering::Acquire) {
            return Ok(());
        }
        Err(self.error().unwrap_or_else(request_body_error))
    }
}

#[derive(Clone, Copy, Debug)]
enum UploadFailure {
    TooLarge,
    Source,
}

impl std::fmt::Display for UploadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("request body production failed")
    }
}

impl std::error::Error for UploadFailure {}

pub(super) fn too_large() -> NetworkError {
    NetworkError::new(
        NetworkErrorKind::RequestTooLarge,
        "request exceeds configured size limit",
    )
}

fn request_body_error() -> NetworkError {
    NetworkError::new(
        NetworkErrorKind::RequestBody,
        "request body could not be sent in full",
    )
}

enum Piece {
    Bytes(Bytes),
    End,
    Error(UploadFailure),
}

struct UploadBody {
    receiver: mpsc::Receiver<Piece>,
    ended: bool,
    status: Arc<UploadStatus>,
}

impl Body for UploadBody {
    type Data = Bytes;
    type Error = UploadFailure;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        if this.ended {
            return Poll::Ready(None);
        }
        match this.receiver.poll_recv(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(Piece::Bytes(bytes))) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
            Poll::Ready(Some(Piece::End)) => {
                this.ended = true;
                this.status.complete.store(true, Ordering::Release);
                Poll::Ready(None)
            }
            Poll::Ready(Some(Piece::Error(error))) => {
                this.ended = true;
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(None) => {
                this.ended = true;
                let _ = this.status.failure.set(UploadFailure::Source);
                Poll::Ready(Some(Err(UploadFailure::Source)))
            }
        }
    }
}

enum Producer {
    Json(Arc<Encoder>),
    Reader(Reader),
}

struct ChunkWriter {
    status: Arc<UploadStatus>,
    sender: mpsc::Sender<Piece>,
    chunk: Vec<u8>,
    chunk_bytes: usize,
    remaining: usize,
}

impl ChunkWriter {
    fn produce(mut self, producer: Producer) {
        let result = match producer {
            Producer::Json(serialize) => serialize(&mut self),
            Producer::Reader(mut reader) => self.read_from(&mut *reader),
        };
        if result.is_ok() && self.status.failure.get().is_none() && self.flush().is_ok() {
            let _ = self.sender.blocking_send(Piece::End);
        } else if !self.sender.is_closed() {
            let failure = *self.status.failure.get_or_init(|| UploadFailure::Source);
            let _ = self.sender.blocking_send(Piece::Error(failure));
        }
    }

    fn read_from(&mut self, reader: &mut dyn Read) -> io::Result<()> {
        while !self.sender.is_closed() {
            // One extra byte distinguishes exact-limit EOF from overflow.
            let capacity = self.chunk_bytes.min(self.remaining.saturating_add(1));
            self.chunk.resize(capacity, 0);
            let count = match reader.read(&mut self.chunk) {
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            if count > self.remaining {
                return Err(self.overflow());
            }
            self.chunk.truncate(count);
            if count == 0 {
                return Ok(());
            }
            self.remaining -= count;
            self.flush()?;
        }
        Err(io::ErrorKind::BrokenPipe.into())
    }

    fn overflow(&self) -> io::Error {
        let _ = self.status.failure.set(UploadFailure::TooLarge);
        io::Error::other(UploadFailure::TooLarge)
    }
}

impl Write for ChunkWriter {
    fn write(&mut self, mut data: &[u8]) -> io::Result<usize> {
        if self.sender.is_closed() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if data.len() > self.remaining {
            return Err(self.overflow());
        }
        let written = data.len();
        self.remaining -= written;
        while !data.is_empty() {
            let take = (self.chunk_bytes - self.chunk.len()).min(data.len());
            if self.chunk.is_empty() {
                self.chunk.reserve_exact(self.chunk_bytes);
            }
            self.chunk.extend_from_slice(&data[..take]);
            if self.chunk.len() == self.chunk_bytes {
                self.flush()?;
            }
            data = &data[take..];
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.chunk.is_empty() {
            self.sender
                .blocking_send(Piece::Bytes(Bytes::from(std::mem::take(&mut self.chunk))))
                .map_err(|_| io::ErrorKind::BrokenPipe)?;
        }
        Ok(())
    }
}
