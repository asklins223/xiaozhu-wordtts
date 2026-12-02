$ErrorActionPreference = "Stop"
Set-Location (Split-Path -Parent $PSScriptRoot)
if ($env:WORDTTS_SKIP_BUNDLE_CHECKS -ne "1") {
    cargo test --locked -p wordtts-protocol --test architecture
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
cargo build --locked --release -p wordtts-desktop -p wordtts-server
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$buildDir = if ($env:CARGO_TARGET_DIR) { Join-Path $env:CARGO_TARGET_DIR "release" } else { Join-Path (Get-Location) "target\release" }
$bundleDir = Join-Path $buildDir "xiaozhu-wordtts-windows"
if (Test-Path $bundleDir) { Remove-Item -Recurse -Force $bundleDir }
New-Item -ItemType Directory -Path $bundleDir | Out-Null
Copy-Item (Join-Path $buildDir "wordtts-desktop.exe") $bundleDir
Copy-Item (Join-Path $buildDir "wordtts-server.exe") $bundleDir
Remove-Item Env:\WORDTTS_SETUP_PAYLOAD -ErrorAction SilentlyContinue
cargo build --locked --release -p wordtts-setup
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
Copy-Item (Join-Path $buildDir "wordtts-setup.exe") (Join-Path $bundleDir "wordtts-uninstall.exe")
Copy-Item (Join-Path (Get-Location) "LICENSE") (Join-Path $bundleDir "LICENSE.txt")
Copy-Item "crates\server\assets\fonts\NotoSansCJK-OFL.txt" $bundleDir
Copy-Item (Join-Path (Get-Location) "crates\desktop\assets\brand.png") (Join-Path $bundleDir "wordtts.png")
Copy-Item (Join-Path (Get-Location) "crates\desktop\assets\wordtts.ico") (Join-Path $bundleDir "wordtts.ico")
$package = cargo pkgid -p wordtts-desktop
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$version = ($package -split '@')[-1]
if (-not (Get-Command vpk -ErrorAction SilentlyContinue)) {
    throw "未找到 vpk，请先安装：dotnet tool install --global vpk"
}
$releases = Join-Path $buildDir "Releases"
& vpk pack -u XiaozhuWordTTS -v $version --packTitle "小猪 WordTTS" --packAuthors xiaozhu -p $bundleDir -e wordtts-desktop.exe -o $releases -c win --icon (Join-Path $bundleDir "wordtts.ico") --shortcuts None
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$setupName = "XiaozhuWordTTS-win-Setup.exe"
$setupPath = Join-Path $releases $setupName
if (-not (Test-Path -LiteralPath $setupPath -PathType Leaf)) { throw "未找到 Velopack 安装组件：$setupPath" }
$payload = Join-Path $buildDir "wordtts-velopack-payload.exe"
Move-Item -LiteralPath $setupPath -Destination $payload -Force
try {
    $env:WORDTTS_SETUP_PAYLOAD = (Resolve-Path -LiteralPath $payload).Path
    cargo build --locked --release -p wordtts-setup
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    Copy-Item -LiteralPath (Join-Path $buildDir "wordtts-setup.exe") -Destination $setupPath -Force
} finally {
    Remove-Item Env:\WORDTTS_SETUP_PAYLOAD -ErrorAction SilentlyContinue
}
Write-Output $releases
