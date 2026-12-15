# Installs the Wubi IME Replica text service (wubi_tsf.dll) for the current machine.
# Requires an elevated PowerShell session. No third-party software is installed or modified.
[CmdletBinding()]
param(
    [string]$DllPath = "",
    [string]$TablePath = ""
)

$ErrorActionPreference = 'Stop'

$Clsid = '{8e6f4b2c-0d71-4f5a-9b3e-6c2d8a1f5e90}'
$ProfileGuid = '{c3a7e5d1-4b92-4e68-9a1f-7d2c6e8b0f34}'
$LangId = '0x00000804'
$TipName = 'Wubi IME Replica'
$ProfileDescription = '五笔复刻'
$DllDescription = 'wubi_tsf.dll'
$InstallDir = Join-Path $env:ProgramFiles 'WubiIME'

# TSF categories used by the Microsoft Wubi TIP.
$Categories = @(
    '{046B8C80-1647-40F7-9B21-B93B81AABC1B}',
    '{13A016DF-560B-46CD-947A-4C3AF1E0E35D}',
    '{25504FB4-7BAB-4BC1-9C69-CF81890F0EF5}',
    '{34745C63-B2F0-4784-8B67-5E12C8701A31}',
    '{364215D9-75BC-11D7-A6EF-00065B84435C}',
    '{3AF314A2-D79F-4B1B-9992-15086D339B05}',
    '{49D2F9CE-1F5E-11D7-A6D3-00065B84435C}',
    '{49D2F9CF-1F5E-11D7-A6D3-00065B84435C}',
    '{74769ee9-4a66-4f9d-90d6-bf8b7c3eb461}',
    '{CCF05DD7-4A87-11D7-A6E2-00065B84435C}'
)

function Assert-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'install.ps1 must be run from an elevated (Administrator) PowerShell session.'
    }
}

function Set-KeyDefault {
    param([string]$Path, [string]$Value)
    if (-not (Test-Path -LiteralPath $Path)) {
        New-Item -Path $Path -Force | Out-Null
    }
    Set-Item -LiteralPath $Path -Value $Value
}

function Ensure-Key {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path)) {
        New-Item -Path $Path -Force | Out-Null
    }
}

Assert-Administrator

$repoRoot = Split-Path -Parent $PSScriptRoot
if (-not $DllPath) {
    $DllPath = Join-Path $repoRoot 'target\release\wubi_tsf.dll'
}
if (-not $TablePath) {
    $TablePath = Join-Path $repoRoot 'data\wubi.yaml'
}
if (-not (Test-Path -LiteralPath $DllPath)) {
    throw "DLL not found: $DllPath (run: cargo build --release -p wubi-tsf --offline)"
}
if (-not (Test-Path -LiteralPath $TablePath)) {
    throw "Code table not found: $TablePath (generate it with: wubi import-lex <ChsWubiNew.lex> --out data\wubi.yaml)"
}

Write-Host "Installing $TipName"
Write-Host "  DLL   : $DllPath"
Write-Host "  Table : $TablePath"
Write-Host "  Target: $InstallDir"

New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
$installedDll = Join-Path $InstallDir 'wubi_tsf.dll'
$installedTable = Join-Path $InstallDir 'wubi.yaml'
Copy-Item -LiteralPath $DllPath -Destination $installedDll -Force
Copy-Item -LiteralPath $TablePath -Destination $installedTable -Force

# COM in-proc server registration.
$clsidKey = "HKLM:\SOFTWARE\Classes\CLSID\$Clsid"
Set-KeyDefault $clsidKey 'Wubi IME Replica Text Service'
$inprocKey = Join-Path $clsidKey 'InprocServer32'
Set-KeyDefault $inprocKey $installedDll
Set-ItemProperty -LiteralPath $inprocKey -Name 'ThreadingModel' -Value 'Apartment'

# TSF TIP registration.
$tipKey = "HKLM:\SOFTWARE\Microsoft\CTF\TIP\$Clsid"
Set-KeyDefault $tipKey $TipName

$categoryItem = Join-Path $tipKey 'Category\Item'
Ensure-Key $categoryItem
$itemKey = Join-Path $categoryItem $Clsid
Ensure-Key $itemKey
Set-ItemProperty -LiteralPath $itemKey -Name 'Description' -Value $DllDescription

$categoryRoot = Join-Path $tipKey 'Category\Category'
Ensure-Key $categoryRoot
foreach ($category in $Categories) {
    Ensure-Key (Join-Path $categoryRoot $category)
    Ensure-Key (Join-Path (Join-Path $categoryRoot $category) $Clsid)
    Ensure-Key (Join-Path $itemKey $category)
}

$languageKey = Join-Path $tipKey "LanguageProfile\$LangId"
Ensure-Key $languageKey
$profileKey = Join-Path $languageKey $ProfileGuid
Ensure-Key $profileKey
Set-ItemProperty -LiteralPath $profileKey -Name 'Description' -Value $ProfileDescription
Set-ItemProperty -LiteralPath $profileKey -Name 'Enable' -Value 1 -Type DWord

Write-Host 'Installed.'
Write-Host 'Enable the keyboard in Windows Settings > Time & Language > Language > 中文 > Options > Keyboards'
Write-Host "look for '$ProfileDescription', then switch with Win+Space."
Write-Host 'If it does not appear immediately, sign out and back in (or restart ctfmon.exe).'
