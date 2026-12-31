$ErrorActionPreference = 'Stop'

$toolsDir = "$(Split-Path -Parent $MyInvocation.MyCommand.Definition)"

$packageArgs = @{
  packageName    = $env:ChocolateyPackageName
  unzipLocation  = $toolsDir
  url64bit       = 'https://github.com/rcieri/glab-tui/releases/download/v0.10.1/glab-tui-windows-amd64.zip'
  checksum64     = '2ba3858938c30a0a7d724f5dae9919d26f84c4568b0b1c5c02c7676f884f2cde'
  checksumType64 = 'sha256'
}

Install-ChocolateyZipPackage @packageArgs
