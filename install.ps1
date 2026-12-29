# Run from a Windows checkout shared with a WSL 2 distribution.
param([string]$Distribution = 'Debian')

$ErrorActionPreference = 'Stop'
if (-not (Get-Command wsl.exe -ErrorAction SilentlyContinue)) {
    throw 'Install WSL 2 with wsl --install -d Debian, then configure Linux as described in README.md.'
}

& wsl.exe --distribution $Distribution --cd $PSScriptRoot --exec bash ./install.sh
if ($LASTEXITCODE -ne 0) {
    throw 'Installation failed. Check the distribution with wsl -l -v and the prerequisites in README.md.'
}
Write-Host "Run wsl.exe -d $Distribution to use AppBox inside Linux."
