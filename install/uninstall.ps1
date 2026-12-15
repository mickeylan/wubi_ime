# Removes the Wubi IME Replica text service registration and installed files.
# Requires an elevated PowerShell session.
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'

$Clsid = '{8e6f4b2c-0d71-4f5a-9b3e-6c2d8a1f5e90}'
$InstallDir = Join-Path $env:ProgramFiles 'WubiIME'

function Assert-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'uninstall.ps1 must be run from an elevated (Administrator) PowerShell session.'
    }
}

Assert-Administrator

$clsidKey = "HKLM:\SOFTWARE\Classes\CLSID\$Clsid"
$tipKey = "HKLM:\SOFTWARE\Microsoft\CTF\TIP\$Clsid"

foreach ($key in @($tipKey, $clsidKey)) {
    if (Test-Path -LiteralPath $key) {
        Remove-Item -LiteralPath $key -Recurse -Force
        Write-Host "Removed $key"
    }
}

if (Test-Path -LiteralPath $InstallDir) {
    Remove-Item -LiteralPath $InstallDir -Recurse -Force
    Write-Host "Removed $InstallDir"
}

Write-Host 'Uninstalled.'
