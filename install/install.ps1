#Requires -Version 5.1
[CmdletBinding()]
param(
    [string]$Version = '0.1.0-preview.2',
    [string]$InstallDir,
    [switch]$Uninstall,
    [switch]$NoModifyPath,
    [switch]$AllowLocalSource,
    [string]$DownloadBase
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$Owner = 'AndyerNotFound/LLL-Agent'
$Target = 'x86_64-pc-windows-msvc'
if ($Version -notmatch '^[0-9]+\.[0-9]+\.[0-9]+(-[A-Za-z0-9]+([.-][A-Za-z0-9]+)*)?$') { throw 'Invalid version.' }
if (-not [Environment]::Is64BitProcess -or $env:PROCESSOR_ARCHITECTURE -ne 'AMD64') { throw 'This preview requires native x64 Windows PowerShell.' }
if (-not $InstallDir) {
    if (-not $env:LOCALAPPDATA) { throw 'LOCALAPPDATA is required.' }
    $InstallDir = Join-Path $env:LOCALAPPDATA 'LLL-Agent\bin'
}
$InstallDir = [IO.Path]::GetFullPath($InstallDir)
if ($InstallDir -match '[\r\n]' -or $InstallDir -eq [IO.Path]::GetPathRoot($InstallDir)) { throw 'Unsafe install directory.' }
if ($AllowLocalSource) {
    if (-not $DownloadBase -or -not [IO.Path]::IsPathRooted($DownloadBase) -or -not (Test-Path -LiteralPath $DownloadBase -PathType Container)) { throw 'Local source requires an absolute directory.' }
} elseif ($DownloadBase) { throw 'Custom downloads require -AllowLocalSource.' }
else { $DownloadBase = 'https://github.com/AndyerNotFound/LLL-Agent/releases/download' }
function Assert-PlainPath([string]$Path) {
    $Current = $Path
    while ($Current) {
        if (Test-Path -LiteralPath $Current) {
            $Item = Get-Item -LiteralPath $Current -Force
            if ($Item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Refusing reparse points in install paths.' }
        }
        $Parent = Split-Path -Parent $Current
        if ($Parent -eq $Current) { break }
        $Current = $Parent
    }
}
function File-Hash([string]$Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant() }
function Normalize-PathEntry([string]$Entry) { [Environment]::ExpandEnvironmentVariables($Entry).Trim().TrimEnd('\').ToLowerInvariant() }
function Fetch([string]$Name, [string]$Destination) {
    if ($AllowLocalSource) { Copy-Item -LiteralPath (Join-Path (Join-Path $DownloadBase "cli-v$Version") $Name) -Destination $Destination }
    else {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        Invoke-WebRequest -UseBasicParsing -Uri "$DownloadBase/cli-v$Version/$Name" -OutFile $Destination -TimeoutSec 180
    }
}
Assert-PlainPath $InstallDir
$null = New-Item -ItemType Directory -Path $InstallDir -Force
$Binary = Join-Path $InstallDir 'lll-agent.exe'
$Receipt = Join-Path $InstallDir '.lll-agent-receipt.json'
$LockPath = Join-Path $InstallDir '.lll-agent-install.lock'
Assert-PlainPath $LockPath
try { $Lock = [IO.File]::Open($LockPath, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None) }
catch { throw 'Another install is active; no files changed.' }
$Stage = Join-Path $InstallDir ('.lll-agent-stage-' + [Guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $Stage
$NewBinary = Join-Path $Stage 'new.exe'
$NewReceipt = Join-Path $Stage 'new.json'
$OldBinary = Join-Path $Stage 'old.exe'
$OldReceipt = Join-Path $Stage 'old.json'
$Zip = Join-Path $Stage 'archive.zip'
$Sums = Join-Path $Stage 'SHA256SUMS'
$Old = $false
$Changed = $false
$Committed = $false
$PathChanged = $false
$UserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$ManagedPath = $false
try {
    foreach ($Path in @($Binary, $Receipt)) { Assert-PlainPath $Path }
    if ((Test-Path -LiteralPath $Binary) -or (Test-Path -LiteralPath $Receipt)) {
        if (-not (Test-Path -LiteralPath $Binary -PathType Leaf) -or -not (Test-Path -LiteralPath $Receipt -PathType Leaf)) { throw 'Foreign or incomplete installation; refusing replacement.' }
        $Record = Get-Content -LiteralPath $Receipt -Raw | ConvertFrom-Json
        if ($Record.schema -ne 1 -or $Record.owner -cne $Owner -or $Record.target -cne $Target -or $Record.sha256 -cne (File-Hash $Binary) -or $Record.managed_path -isnot [bool]) { throw 'Unrecognized or modified installation; refusing overwrite/removal.' }
        $ManagedPath = $Record.managed_path
        $Old = $true
    }
    if ($Uninstall) {
        if (-not $Old) { throw 'No script-owned installation found.' }
        # Keep the PATH entry if other programs now share this directory.
        $Others = @(Get-ChildItem -LiteralPath $InstallDir -Force | Where-Object { $_.Name -notin @('lll-agent.exe', '.lll-agent-receipt.json', '.lll-agent-install.lock', (Split-Path -Leaf $Stage)) })
        $NextPath = $UserPath
        if ($ManagedPath -and $Others.Count -eq 0) {
            $NextPath = (@($UserPath -split ';' | Where-Object { (Normalize-PathEntry $_) -ne (Normalize-PathEntry $InstallDir) }) -join ';')
        }
    } else {
        $Asset = "lll-agent-$Target.zip"
        Fetch 'SHA256SUMS' $Sums
        Fetch $Asset $Zip
        $Entries = @(Get-Content -LiteralPath $Sums | Where-Object { $_ -match ('^[0-9a-fA-F]{64}  ' + [regex]::Escape($Asset) + '$') })
        $Named = @(Get-Content -LiteralPath $Sums | Where-Object { ($_ -split '\s+')[-1] -ceq $Asset })
        if ($Entries.Count -ne 1 -or $Named.Count -ne 1) { throw 'Missing, invalid or duplicate checksum.' }
        $Expected = $Entries[0].Substring(0,64).ToLowerInvariant()
        if ((File-Hash $Zip) -cne $Expected) { throw 'SHA256 mismatch; old installation unchanged.' }
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $Archive = [IO.Compression.ZipFile]::OpenRead($Zip)
        try {
            $Files = @($Archive.Entries | Where-Object { $_.FullName -ceq 'lll-agent.exe' })
            if ($Files.Count -ne 1 -or $Files[0].Length -gt 104857600 -or (($Files[0].ExternalAttributes -shr 16) -band 0xF000) -eq 0xA000) { throw 'Archive binary is missing, duplicated, oversized or a symlink.' }
            [IO.Compression.ZipFileExtensions]::ExtractToFile($Files[0], $NewBinary, $false)
        } finally { $Archive.Dispose() }
        $Info = New-Object Diagnostics.ProcessStartInfo
        $Info.FileName = $NewBinary
        $Info.Arguments = '--version'
        $Info.UseShellExecute = $false
        $Info.CreateNoWindow = $true
        $Info.RedirectStandardOutput = $true
        $Info.RedirectStandardError = $true
        $Process = [Diagnostics.Process]::Start($Info)
        try {
            if (-not $Process.WaitForExit(10000)) { $Process.Kill(); $null = $Process.WaitForExit(5000); throw 'Version check timed out.' }
            if ($Process.ExitCode -ne 0 -or $Process.StandardOutput.ReadToEnd().Trim() -cne "lll-agent $Version") { throw 'Binary version check failed.' }
        } finally { $Process.Dispose() }
        $NextPath = $UserPath
        $HasPath = @($UserPath -split ';' | Where-Object { (Normalize-PathEntry $_) -eq (Normalize-PathEntry $InstallDir) }).Count -gt 0
        if (-not $NoModifyPath -and -not $HasPath) {
            if ($UserPath) { $NextPath = "$UserPath;$InstallDir" } else { $NextPath = $InstallDir }
            $ManagedPath = $true
        }
        $Json = [ordered]@{ schema=1; owner=$Owner; version=$Version; target=$Target; sha256=(File-Hash $NewBinary); managed_path=$ManagedPath } | ConvertTo-Json
        [IO.File]::WriteAllText($NewReceipt, $Json, (New-Object Text.UTF8Encoding($false)))
    }
    # Rename running Windows EXEs aside; rollback only exact files we created.
    if ($Old) {
        Move-Item -LiteralPath $Binary -Destination $OldBinary
        try { Move-Item -LiteralPath $Receipt -Destination $OldReceipt }
        catch { Move-Item -LiteralPath $OldBinary -Destination $Binary; throw }
    }
    $Changed = $true
    if (-not $Uninstall) {
        Move-Item -LiteralPath $NewBinary -Destination $Binary
        Move-Item -LiteralPath $NewReceipt -Destination $Receipt
    }
    if ($NextPath -cne $UserPath) {
        $PathChanged = $true
        [Environment]::SetEnvironmentVariable('Path', $NextPath, 'User')
    }
    $Committed = $true
    if ($Uninstall) { Write-Output 'Removed script-owned binary. Configuration/history retained.' }
    else { Write-Output "Installed lll-agent $Version. Open a new terminal, then run: lll-agent doctor" }
} finally {
    if (-not $Committed -and $Changed) {
        foreach ($Path in @($Binary, $Receipt)) { if (Test-Path -LiteralPath $Path) { Remove-Item -LiteralPath $Path -Force } }
        if ($Old) {
            Move-Item -LiteralPath $OldBinary -Destination $Binary
            Move-Item -LiteralPath $OldReceipt -Destination $Receipt
        }
    }
    if (-not $Committed -and $PathChanged) { [Environment]::SetEnvironmentVariable('Path', $UserPath, 'User') }
    foreach ($Path in @($NewBinary, $NewReceipt, $OldBinary, $OldReceipt, $Zip, $Sums)) {
        if (Test-Path -LiteralPath $Path) { Remove-Item -LiteralPath $Path -Force }
    }
    if (Test-Path -LiteralPath $Stage) { Remove-Item -LiteralPath $Stage } # Empty only; no recursive cleanup.
    $Lock.Dispose()
    # Persistent empty lock file avoids the open/unlink race between installers.
}
