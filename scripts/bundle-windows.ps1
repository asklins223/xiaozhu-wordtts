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
$package = cargo pkgid -p wordtts-desktop
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$version = ($package -split '@')[-1]
$arch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "aarch64" } else { "x86_64" }
$archive = Join-Path $buildDir "xiaozhu-wordtts-$version-windows-$arch.zip"
if (Test-Path $archive) { Remove-Item -Force $archive }
Compress-Archive -Path (Join-Path $bundleDir "*") -DestinationPath $archive
Write-Output $archive
