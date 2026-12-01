#!/usr/bin/env bash
# 不用 Gradle / Maven，只靠 JDK 自带的 javac + java。
# 这样 Termux、Android、Linux、macOS、Windows(MSYS/Git Bash) 都能一套跑通。
#
#   ./build.sh          # 编译主代码 + 自测
#   ./build.sh run      # 编译后跑 Demo
#   ./build.sh test     # 只跑自测
#   ./build.sh clean    # 清理产物
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT"

OUT="out"
OUT_TEST="out-test"

clean() {
    rm -rf "$OUT" "$OUT_TEST" sources.txt test-sources.txt
}

need_jdk() {
    if ! command -v javac >/dev/null 2>&1; then
        echo "找不到 javac。Termux 上装：pkg install openjdk-17" >&2
        exit 1
    fi
}

compile_main() {
    need_jdk
    mkdir -p "$OUT"
    find src/main/java -name '*.java' > sources.txt
    javac -encoding UTF-8 -Xlint:-options -d "$OUT" @sources.txt
    echo "main: $(wc -l < sources.txt | tr -d ' ') 个源文件 → $OUT/"
}

compile_test() {
    mkdir -p "$OUT_TEST"
    find src/test/java -name '*.java' > test-sources.txt
    javac -encoding UTF-8 -cp "$OUT" -Xlint:-options -d "$OUT_TEST" @test-sources.txt
    echo "test: $(wc -l < test-sources.txt | tr -d ' ') 个源文件 → $OUT_TEST/"
}

run_test() {
    java -Dfile.encoding=UTF-8 -cp "$OUT:$OUT_TEST" lll.agent.wfadnf.SelfTest
}

case "${1:-all}" in
    clean) clean ;;
    test)  compile_main; compile_test; run_test ;;
    run)   compile_main; java -Dfile.encoding=UTF-8 -cp "$OUT" lll.agent.wfadnf.Main "${2:-all}" ;;
    all|"")
        compile_main
        compile_test
        run_test
        ;;
    *)
        echo "用法: $0 [all|run|test|clean]" >&2
        exit 2
        ;;
esac
