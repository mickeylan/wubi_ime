# Installs the Mulong Wubi text service (wubi_tsf.dll) for the current machine.
# Requires an elevated PowerShell session. No third-party software is installed or modified.
[CmdletBinding()]
param(
    [string]$DllPath = "",
    [string]$TablePath = "",
    [string]$SettingsPath = "",
    [string]$InstallDir = (Join-Path $env:ProgramFiles 'WubiIME')
)

$ErrorActionPreference = 'Stop'

$Clsid = '{8e6f4b2c-0d71-4f5a-9b3e-6c2d8a1f5e90}'
$ProfileGuid = '{c3a7e5d1-4b92-4e68-9a1f-7d2c6e8b0f34}'
$LangId = '0x00000804'
# Built from code points so the script stays ASCII: Windows PowerShell 5.1 reads BOM-less
# UTF-8 scripts in the ANSI code page, which garbles CJK literals.
$TipName = -join [char[]](0x7267, 0x9F99, 0x4E94, 0x7B14)  # Mulong Wubi
$ProfileDescription = $TipName
$ChineseLabel = -join [char[]](0x4E2D, 0x6587)  # "Chinese"
$DllDescription = 'wubi_tsf.dll'

# TSF categories for a plain in-process keyboard TIP. Do not copy the Microsoft Wubi
# list: its TIPCAP_LOCALSERVER / DUALMODE / COMLESS entries make TSF activate the TIP
# out of process (ChsIME.exe style), so an InprocServer32 DLL is never loaded.
$Categories = @(
    '{34745C63-B2F0-4784-8B67-5E12C8701A31}',  # GUID_TFCAT_TIP_KEYBOARD
    '{13A016DF-560B-46CD-947A-4C3AF1E0E35D}',  # GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT
    '{25504FB4-7BAB-4BC1-9C69-CF81890F0EF5}'   # GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT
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
$RootChartPath = Join-Path $repoRoot 'assets\wubi-roots.jpg'
$IconPath = Join-Path $repoRoot 'assets\mulong.ico'
# Persist an absolute DLL path in COM registration, including for custom destinations.
$InstallDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($InstallDir)
if (-not $DllPath) {
    $DllPath = Join-Path $repoRoot 'target\release\wubi_tsf.dll'
}
if (-not $TablePath) {
    $TablePath = Join-Path $repoRoot 'data\wubi.yaml'
}
if (-not $SettingsPath) {
    $SettingsPath = Join-Path $repoRoot 'target\release\wubi-settings.exe'
}
if (-not (Test-Path -LiteralPath $DllPath)) {
    throw "DLL not found: $DllPath (run: cargo build --release -p wubi-tsf --offline)"
}
if (-not (Test-Path -LiteralPath $TablePath)) {
    throw "Code table not found: $TablePath (generate it with: wubi import-lex <ChsWubiNew.lex> --out data\wubi.yaml)"
}
if (-not (Test-Path -LiteralPath $SettingsPath)) {
    throw "Settings app not found: $SettingsPath (run: cargo build --release -p wubi-settings --offline)"
}
if (-not (Test-Path -LiteralPath $RootChartPath -PathType Leaf)) {
    throw "Root chart not found: $RootChartPath"
}
if (-not (Test-Path -LiteralPath $IconPath -PathType Leaf)) {
    throw "Brand icon not found: $IconPath"
}

Write-Host "Installing $TipName"
Write-Host "  DLL   : $DllPath"
Write-Host "  Table : $TablePath"
Write-Host "  Setup : $SettingsPath"
Write-Host "  Target: $InstallDir"

function Install-Binary {
    param([string]$Source, [string]$Target)
    try {
        Copy-Item -LiteralPath $Source -Destination $Target -Force
    } catch {
        # A running app still has the old file loaded. A loaded image cannot be overwritten but
        # can be renamed; the app keeps the old image and newly started apps load the new file.
        $stale = "$Target.old-$(Get-Date -Format yyyyMMddHHmmss)"
        Write-Host "  $(Split-Path -Leaf $Target) is in use; moving it aside to $(Split-Path -Leaf $stale)"
        Move-Item -LiteralPath $Target -Destination $stale -Force
        Copy-Item -LiteralPath $Source -Destination $Target -Force
    }
    Get-ChildItem -LiteralPath (Split-Path -Parent $Target) -Filter "$(Split-Path -Leaf $Target).old-*" |
        ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue }
}

New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
$installedDll = Join-Path $InstallDir 'wubi_tsf.dll'
$installedTable = Join-Path $InstallDir 'wubi.yaml'
$installedIcon = Join-Path $InstallDir 'mulong.ico'
Install-Binary $DllPath $installedDll
# Opened by right-clicking the status bar; the DLL looks for it next to itself.
Install-Binary $SettingsPath (Join-Path $InstallDir 'wubi-settings.exe')
Copy-Item -LiteralPath $TablePath -Destination $installedTable -Force
Copy-Item -LiteralPath $RootChartPath -Destination (Join-Path $InstallDir 'wubi-roots.jpg') -Force
Copy-Item -LiteralPath $IconPath -Destination $installedIcon -Force

# COM in-proc server registration.
$clsidKey = "HKLM:\SOFTWARE\Classes\CLSID\$Clsid"
Set-KeyDefault $clsidKey $TipName
$inprocKey = Join-Path $clsidKey 'InprocServer32'
Set-KeyDefault $inprocKey $installedDll
Set-ItemProperty -LiteralPath $inprocKey -Name 'ThreadingModel' -Value 'Apartment'

# TSF TIP registration.
$tipKey = "HKLM:\SOFTWARE\Microsoft\CTF\TIP\$Clsid"
Set-KeyDefault $tipKey $TipName

# Rebuild the category subtree so categories dropped by a newer version do not linger.
$categoryBase = Join-Path $tipKey 'Category'
if (Test-Path -LiteralPath $categoryBase) {
    Remove-Item -LiteralPath $categoryBase -Recurse -Force
}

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
# A standalone ICO uses index 0. The absolute installed path also supports custom directories.
Set-ItemProperty -LiteralPath $profileKey -Name 'IconFile' -Value $installedIcon
Set-ItemProperty -LiteralPath $profileKey -Name 'IconIndex' -Value 0 -Type DWord

# Add the profile to the current user's input method list (Win+Space). HKLM registration
# alone only makes the TIP available; Windows switches only between profiles in this list.
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class WubiInputDll {
    [DllImport("input.dll", CharSet = CharSet.Unicode)]
    public static extern bool InstallLayoutOrTip(string psz, uint dwFlags);
}
'@
$userProfile = "0804:$Clsid$ProfileGuid"
if ([WubiInputDll]::InstallLayoutOrTip($userProfile, 0)) {
    Write-Host "  Added $userProfile to the current user's input methods."
} else {
    Write-Warning "InstallLayoutOrTip($userProfile) failed; add '$ProfileDescription' in Windows Settings instead."
}

Write-Host "Installed $TipName."
Write-Host "Enable the keyboard in Windows Settings > Time & Language > Language > $ChineseLabel > Options > Keyboards"
Write-Host "look for '$ProfileDescription', then switch with Win+Space."
Write-Host 'If it does not appear immediately, sign out and back in (or restart ctfmon.exe).'
