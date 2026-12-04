#Requires -Version 5.1
param([Parameter(Mandatory=$true)][string]$MsiPath)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$Msi = (Resolve-Path -LiteralPath $MsiPath).Path
$Binary = Join-Path $env:LOCALAPPDATA 'LLL-Agent-MSI\bin\lll-agent.exe'
if (Test-Path -LiteralPath $Binary) { throw 'Refusing to touch an existing MSI installation.' }
$OriginalPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$Log = Join-Path $env:RUNNER_TEMP 'lll-agent-msi-install.log'
function Run-Msi([string]$Operation) {
    $Arguments = @($Operation, ('"' + $Msi + '"'), '/qn', '/norestart', '/l*vx', ('"' + $Log + '"'))
    $Process = Start-Process -FilePath 'msiexec.exe' -ArgumentList $Arguments -PassThru
    try {
        if (-not $Process.WaitForExit(120000)) { $Process.Kill(); throw 'MSI operation timed out.' }
        if ($Process.ExitCode -notin @(0, 3010)) {
            if (Test-Path -LiteralPath $Log) { Get-Content -LiteralPath $Log -Tail 60 | Out-Host }
            throw "MSI operation failed: $($Process.ExitCode)"
        }
    } finally { $Process.Dispose() }
}
try {
    Run-Msi '/i'
    $Version = & $Binary --version
    if ($LASTEXITCODE -ne 0 -or $Version -cne 'lll-agent 0.1.0-preview.1') { throw 'MSI installed binary version is wrong.' }
    $Report = & $Binary doctor --json | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or -not $Report.success) { throw 'MSI diagnostics failed.' }
} finally {
    if (Test-Path -LiteralPath $Binary) { Run-Msi '/x' }
}
if (Test-Path -LiteralPath $Binary) { throw 'MSI uninstall left its executable.' }
if ([Environment]::GetEnvironmentVariable('Path', 'User') -cne $OriginalPath) { throw 'MSI uninstall did not restore user PATH.' }
Write-Output 'PASS: actual per-user MSI install/version/SQLite diagnostics/uninstall/PATH restoration.'
