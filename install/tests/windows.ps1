#Requires -Version 5.1
param([Parameter(Mandatory=$true)][string]$BinaryPath)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$Installer = Join-Path (Split-Path -Parent $PSScriptRoot) 'install.ps1'
$Root = Join-Path ([IO.Path]::GetTempPath()) ('lll-agent-test-' + [Guid]::NewGuid().ToString('N'))
$Release = Join-Path $Root 'source\cli-v0.1.0-preview.4'
$Source = Split-Path -Parent $Release
$Directory = Join-Path $Root 'install with spaces'
$null = New-Item -ItemType Directory -Path $Release -Force
$Asset = Join-Path $Release 'lll-agent-x86_64-pc-windows-msvc.zip'
$Sums = Join-Path $Release 'SHA256SUMS'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$Archive = [IO.Compression.ZipFile]::Open($Asset, 'Create')
try { $null = [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($Archive, (Resolve-Path -LiteralPath $BinaryPath).Path, 'lll-agent.exe') }
finally { $Archive.Dispose() }
$Sum = (Get-FileHash -LiteralPath $Asset -Algorithm SHA256).Hash.ToLowerInvariant() + '  ' + (Split-Path -Leaf $Asset)
[IO.File]::WriteAllText($Sums, $Sum + "`n")
$OriginalPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$Passed = 0
function Install-Test([bool]$Expected, [hashtable]$Extra = @{}) {
    $Failed = $false
    try { & $Installer -InstallDir $Directory -DownloadBase $Source -AllowLocalSource -NoModifyPath @Extra | Out-Host }
    catch { $Failed = $true }
    if ($Failed -eq $Expected) { throw "Unexpected installer result, expected success=$Expected" }
    $script:Passed++
}
try {
    # PowerShell parser is also used as a syntax check under Windows PowerShell 5.1.
    $Tokens = $null; $Errors = $null
    $null = [Management.Automation.Language.Parser]::ParseFile($Installer, [ref]$Tokens, [ref]$Errors)
    if ($Errors.Count -ne 0) { throw 'Installer syntax check failed.' }
    Install-Test $true
    $Binary = Join-Path $Directory 'lll-agent.exe'
    $Before = (Get-FileHash -LiteralPath $Binary).Hash
    Install-Test $true
    if ((Get-FileHash -LiteralPath $Binary).Hash -ne $Before) { throw 'Reinstall changed binary unexpectedly.' }
    foreach ($Bad in @('', "$Sum`n$Sum`n", ('0' * 64 + '  ' + (Split-Path -Leaf $Asset)))) {
        [IO.File]::WriteAllText($Sums, $Bad)
        Install-Test $false
        if ((Get-FileHash -LiteralPath $Binary).Hash -ne $Before) { throw 'Checksum failure changed old installation.' }
    }
    [IO.File]::WriteAllText($Sums, $Sum + "`n")
    Install-Test $false @{ Version = '../escape' }
    $Sentinel = Join-Path $Directory 'keep.txt'
    [IO.File]::WriteAllText($Sentinel, 'keep')
    Install-Test $true @{ Uninstall = $true }
    if (-not (Test-Path -LiteralPath $Sentinel) -or (Test-Path -LiteralPath $Binary)) { throw 'Uninstall changed unrelated files.' }
    [IO.File]::WriteAllText($Binary, 'foreign')
    Install-Test $false
    Install-Test $false @{ Uninstall = $true }
    if ([IO.File]::ReadAllText($Binary) -cne 'foreign') { throw 'Foreign binary was overwritten.' }
    if ([Environment]::GetEnvironmentVariable('Path', 'User') -cne $OriginalPath) { throw 'NoModifyPath polluted user PATH.' }
    Write-Output "PASS: $Passed Windows installer scenarios; checksum, ownership, reinstall, uninstall and PATH isolation."
} finally {
    # Exact test-owned files only, no recursive or glob cleanup.
    foreach ($File in @((Join-Path $Directory 'lll-agent.exe'), (Join-Path $Directory '.lll-agent-receipt.json'), (Join-Path $Directory '.lll-agent-install.lock'), (Join-Path $Directory 'keep.txt'), $Asset, $Sums)) {
        if (Test-Path -LiteralPath $File) { Remove-Item -LiteralPath $File -Force }
    }
    foreach ($Folder in @($Directory, $Release, $Source, $Root)) { if (Test-Path -LiteralPath $Folder) { Remove-Item -LiteralPath $Folder } }
}
