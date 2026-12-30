# Builds nr-blood.exe on Windows (x64) into dist\.
#
# Needs, once:
#   winget install LLVM.LLVM
#   winget install Microsoft.VisualStudio.2022.BuildTools --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
#   Blood 0.0.28, with install.ps1 from https://github.com/anomalyco/blood (tools/install)
# Then, in this folder:
#   powershell -ExecutionPolicy Bypass -File build.ps1
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot
if (-not (Get-Command blood -ErrorAction SilentlyContinue)) { throw "Install Blood first; see the top of this file." }
if ((blood --version | Out-String) -notmatch "0\.0\.28") { Write-Warning "Written for Blood 0.0.28; another version may refuse it." }
New-Item -ItemType Directory -Force dist | Out-Null
blood build --release --opt z --lto full -o dist\nr-blood.exe
if ($LASTEXITCODE -ne 0) { throw "The build failed." }
(Get-Item dist\nr-blood.exe).Length
