$ErrorActionPreference = "Stop"
Set-Location (Split-Path -Parent $PSScriptRoot)
if ($env:WORDTTS_SKIP_BUNDLE_CHECKS -ne "1") {
    cargo test --locked -p wordtts-protocol --test architecture
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
cargo build --locked --workspace --release
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$buildDir = if ($env:CARGO_TARGET_DIR) { Join-Path $env:CARGO_TARGET_DIR "release" } else { Join-Path (Get-Location) "target\release" }
$bundleDir = Join-Path $buildDir "xiaozhu-wordtts-windows"
if (Test-Path $bundleDir) { Remove-Item -Recurse -Force $bundleDir }
New-Item -ItemType Directory -Path $bundleDir | Out-Null
Copy-Item (Join-Path $buildDir "wordtts-desktop.exe") $bundleDir
Copy-Item (Join-Path $buildDir "wordtts-server.exe") $bundleDir
Copy-Item (Join-Path (Get-Location) "LICENSE") (Join-Path $bundleDir "LICENSE.txt")
Copy-Item (Join-Path (Get-Location) "crates\desktop\assets\brand.png") (Join-Path $bundleDir "wordtts.png")
Copy-Item (Join-Path (Get-Location) "crates\desktop\assets\wordtts.ico") (Join-Path $bundleDir "wordtts.ico")
$package = cargo pkgid -p wordtts-desktop
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$version = ($package -split '@')[-1]
if (-not (Get-Command vpk -ErrorAction SilentlyContinue)) {
    throw "未找到 vpk，请先安装：dotnet tool install --global vpk"
}
$releases = Join-Path $buildDir "Releases"
$splash = Join-Path (Get-Location) "crates\desktop\assets\installer-splash.png"
& vpk pack -u XiaozhuWordTTS -v $version --packTitle "小猪 WordTTS" --packAuthors xiaozhu -p $bundleDir -e wordtts-desktop.exe -o $releases -c win --icon (Join-Path $bundleDir "wordtts.ico") --splashImage $splash --splashProgressColor "#1A73FC"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$glass = Join-Path $buildDir "wordtts-setup.exe"
if (-not (Test-Path $glass)) { throw "未找到玻璃安装器 wordtts-setup.exe" }
Copy-Item $glass (Join-Path $releases "xiaozhu-wordtts-setup.exe") -Force
Write-Output $releases
