# Run with pwsh -NoProfile -File tests/installer_windows.ps1 on Windows.
$ErrorActionPreference = 'Stop'
$installer = Join-Path $PSScriptRoot '..\scripts\install.ps1'
$mirror = Join-Path $PSScriptRoot '..\site\install.ps1'
if ((Get-FileHash -LiteralPath $installer).Hash -ne (Get-FileHash -LiteralPath $mirror).Hash) {
    throw 'The two Windows installers differ.'
}

# Exercise the real archive, checksum and replacement code without downloading or running a binary.
function Invoke-WebRequest {
    param([switch]$UseBasicParsing, [string]$Uri, [string]$OutFile)
    $source = Join-Path $fixtureDir ([IO.Path]::GetFileName($Uri))
    Copy-Item -LiteralPath $source -Destination $OutFile
}

$oldBin = $env:DESKDIVE_INSTALL_DIR
$oldBase = $env:DESKDIVE_BASE_URL
$oldCwd = [Environment]::CurrentDirectory
$tempDir = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\')
$testName = 'deskdive-' + [IO.Path]::GetRandomFileName()
$fixtureDir = (New-Item -ItemType Directory -Path (Join-Path $tempDir $testName)).FullName
Push-Location
try {
    $env:DESKDIVE_BASE_URL = 'https://example.invalid'
    $asset = 'deskdive-x86_64-pc-windows-msvc.zip'
    $archive = Join-Path $fixtureDir $asset
    $stub = Join-Path $fixtureDir 'deskdive.exe'
    [IO.File]::WriteAllText($stub, 'fixture')
    Compress-Archive -LiteralPath $stub -DestinationPath $archive
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $archive).Hash
    [IO.File]::WriteAllText((Join-Path $fixtureDir 'SHA256SUMS'), "$hash  $asset")

    $project = (New-Item -ItemType Directory -Path (Join-Path $fixtureDir 'project')).FullName
    Set-Location -LiteralPath $project
    [Environment]::CurrentDirectory = $fixtureDir

    $env:DESKDIVE_INSTALL_DIR = Join-Path $project 'absolute path'
    [void][IO.Directory]::CreateDirectory($env:DESKDIVE_INSTALL_DIR)
    $existing = Join-Path $env:DESKDIVE_INSTALL_DIR 'deskdive.exe'
    [IO.File]::WriteAllText($existing, 'old')
    $null = & $installer 3>$null
    if ([IO.File]::ReadAllText($existing) -ne 'fixture') { throw 'Absolute path replacement failed.' }

    $env:DESKDIVE_INSTALL_DIR = '.\tools\bin'
    $null = & $installer 3>$null
    if (Test-Path -LiteralPath (Join-Path $fixtureDir 'tools')) { throw 'Installed under the process directory.' }
    if ([IO.File]::ReadAllText((Join-Path $project 'tools\bin\deskdive.exe')) -ne 'fixture') {
        throw 'Relative path installation failed.'
    }
} finally {
    [Environment]::CurrentDirectory = $oldCwd
    Pop-Location
    $env:DESKDIVE_INSTALL_DIR = $oldBin
    $env:DESKDIVE_BASE_URL = $oldBase
    if ((Split-Path -Parent $fixtureDir) -eq $tempDir -and (Split-Path -Leaf $fixtureDir) -eq $testName) {
        Remove-Item -LiteralPath $fixtureDir -Recurse -Force
    }
}
Write-Output 'Windows installer path checks passed.'
