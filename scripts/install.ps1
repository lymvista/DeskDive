$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$version = if ($env:DESKDIVE_VERSION) { $env:DESKDIVE_VERSION } else { 'latest' }
$repo = 'https://github.com/lymvista/DeskDive'
$base = if ($env:DESKDIVE_BASE_URL) {
    $env:DESKDIVE_BASE_URL.TrimEnd('/')
} elseif ($version -eq 'latest') {
    "$repo/releases/latest/download"
} else {
    "$repo/releases/download/$version"
}
$bin = if ($env:DESKDIVE_INSTALL_DIR) {
    if ([IO.Path]::IsPathRooted($env:DESKDIVE_INSTALL_DIR)) {
        $env:DESKDIVE_INSTALL_DIR
    } else {
        [IO.Path]::Combine($ExecutionContext.SessionState.Path.CurrentFileSystemLocation.ProviderPath, $env:DESKDIVE_INSTALL_DIR)
    }
} else {
    Join-Path $env:LOCALAPPDATA 'DeskDive\bin'
}
$asset = 'deskdive-x86_64-pc-windows-msvc.zip'
# Installer messages follow the system language (Vietnamese or English).
$vi = [Globalization.CultureInfo]::CurrentUICulture.TwoLetterISOLanguageName -eq 'vi'
$msgBadSums = if ($vi) { "Thiếu mục SHA256SUMS cho $asset hoặc mục đó không hợp lệ." } else { "Missing or invalid SHA256SUMS entry for $asset." }
$msgShaMismatch = if ($vi) { "SHA256 của $asset không khớp." } else { "SHA256 mismatch for $asset." }
$msgShaVerified = if ($vi) { 'Đã xác minh SHA256:' } else { 'SHA256 verified:' }
$msgExpectedOne = if ($vi) { "$asset phải chứa đúng một tệp deskdive.exe." } else { "Expected one deskdive.exe in $asset." }
$msgInstalled = if ($vi) { 'Đã cài DeskDive tại' } else { 'Installed' }
$msgNotOnPath = if ($vi) { 'Thư mục cài đặt chưa có trong PATH người dùng. Với phiên này, chạy:' } else { 'The install directory is not on your user PATH. For this session, run:' }
$msgNext = if ($vi) { 'Bước tiếp theo: deskdive doctor' } else { 'Next step: deskdive doctor' }
$bin = [IO.Directory]::CreateDirectory($bin).FullName
$stage = [IO.Directory]::CreateDirectory((Join-Path $bin ([IO.Path]::GetRandomFileName()))).FullName
try {
    $archive = Join-Path $stage $asset
    $manifest = Join-Path $stage 'SHA256SUMS'
    Invoke-WebRequest -UseBasicParsing -Uri "$base/$asset" -OutFile $archive
    Invoke-WebRequest -UseBasicParsing -Uri "$base/SHA256SUMS" -OutFile $manifest
    $pattern = '^([0-9a-fA-F]{64})\s+\*?(?:\./)?' + [regex]::Escape($asset) + '$'
    $expected = @(foreach ($line in Get-Content -LiteralPath $manifest) {
        if ($line -cmatch $pattern) { $Matches[1] }
    })
    if ($expected.Count -ne 1) { throw $msgBadSums }
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $archive).Hash
    if ($hash -ne $expected[0]) { throw $msgShaMismatch }
    Write-Output "$msgShaVerified $asset"

    $unpacked = Join-Path $stage 'unpacked'
    Expand-Archive -LiteralPath $archive -DestinationPath $unpacked
    $files = @(Get-ChildItem -LiteralPath $unpacked -Recurse -File -Filter 'deskdive.exe')
    if ($files.Count -ne 1 -or $files[0].Length -eq 0) {
        throw $msgExpectedOne
    }
    $destination = Join-Path $bin 'deskdive.exe'
    if ([IO.File]::Exists($destination)) {
        [IO.File]::Replace($files[0].FullName, $destination, (Join-Path $stage 'previous.exe'))
    } else {
        [IO.File]::Move($files[0].FullName, $destination)
    }
    Write-Output "$msgInstalled $destination"
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force
}
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if (($userPath -split ';') -notcontains $bin) {
    Write-Warning $msgNotOnPath
    Write-Output ('$env:Path = ''' + $bin.Replace("'", "''") + ';'' + $env:Path')
}
Write-Output $msgNext
