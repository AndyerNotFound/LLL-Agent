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
    if ($LASTEXITCODE -ne 0 -or $Version -cne 'lll-agent 0.1.0-preview.4') { throw 'MSI installed binary version is wrong.' }
    $Report = & $Binary doctor --json | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or -not $Report.success) { throw 'MSI diagnostics failed.' }
} finally {
    if (Test-Path -LiteralPath $Binary) { Run-Msi '/x' }
}
if (Test-Path -LiteralPath $Binary) { throw 'MSI uninstall left its executable.' }
# Windows Installer may normalize case, trailing slashes or an empty delimiter.
# Compare ordered effective entries, not formatting, and still reject every
# added/removed/reordered directory. Never print PATH contents into CI logs.
function Normalize-Entries([string]$Value) {
    @($Value -split ';' | Where-Object { $_.Trim() } | ForEach-Object {
        [Environment]::ExpandEnvironmentVariables($_).Trim().TrimEnd('\').ToLowerInvariant()
    })
}
$AfterPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$Before = @(Normalize-Entries $OriginalPath)
$After = @(Normalize-Entries $AfterPath)
if (($Before -join ';') -cne ($After -join ';')) {
    Write-Output "PATH integrity mismatch: original entries=$($Before.Count), remaining entries=$($After.Count). Values withheld."
    throw 'MSI uninstall changed effective user PATH entries.'
}
Write-Output 'PASS: actual per-user MSI install/version/SQLite diagnostics/uninstall/PATH restoration.'
