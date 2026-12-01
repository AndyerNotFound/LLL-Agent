# Windows 版构建脚本，不依赖 Gradle。
#   .\build.ps1          编译 + 自测
#   .\build.ps1 run      跑 Demo
#   .\build.ps1 test     只跑自测
#   .\build.ps1 clean    清理
param([string]$Task = "all", [string]$Scenario = "all")

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $MyInvocation.MyCommand.Definition
Set-Location $root

function Clean-Out {
    Remove-Item -Recurse -Force out, out-test -ErrorAction SilentlyContinue
    Remove-Item -Force sources.txt, test-sources.txt -ErrorAction SilentlyContinue
}

function Build-Main {
    if (-not (Get-Command javac -ErrorAction SilentlyContinue)) {
        Write-Error "找不到 javac，请先安装 JDK 并加入 PATH"
    }
    New-Item -ItemType Directory -Force -Path out | Out-Null
    $files = Get-ChildItem -Path src/main/java -Recurse -Filter *.java | ForEach-Object { $_.FullName }
    $files | Set-Content -Encoding UTF8 sources.txt
    javac -encoding UTF-8 -d out "@sources.txt"
    Write-Host "main: $($files.Count) 个源文件 -> out\"
}

function Build-Test {
    New-Item -ItemType Directory -Force -Path out-test | Out-Null
    $files = Get-ChildItem -Path src/test/java -Recurse -Filter *.java | ForEach-Object { $_.FullName }
    $files | Set-Content -Encoding UTF8 test-sources.txt
    javac -encoding UTF-8 -cp out -d out-test "@test-sources.txt"
    Write-Host "test: $($files.Count) 个源文件 -> out-test\"
}

switch ($Task) {
    "clean" { Clean-Out }
    # PowerShell 会把 -Dfile.encoding=UTF-8 拆成两个参数，必须加引号
    "test"  { Build-Main; Build-Test; java "-Dfile.encoding=UTF-8" -cp "out;out-test" lll.agent.wfadnf.SelfTest }
    "run"   { Build-Main; java "-Dfile.encoding=UTF-8" -cp out lll.agent.wfadnf.Main $Scenario }
    default {
        Build-Main
        Build-Test
        java "-Dfile.encoding=UTF-8" -cp "out;out-test" lll.agent.wfadnf.SelfTest
    }
}
