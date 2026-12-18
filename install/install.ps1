# Installs the Mulong Wubi text service (wubi_tsf.dll) for the current machine.
# Requires an elevated PowerShell session. No third-party software is installed or modified.
[CmdletBinding()]
param(
    [string]$DllPath = "",
    [string]$TablePath = "",
    [string]$SettingsPath = "",
    [string]$LexdPath = "",
    [string]$InstallDir = (Join-Path $env:ProgramFiles 'WubiIME'),
    # AI base package: wubi-ai.exe plus the llama.cpp CPU DLLs. Skipped when not built.
    [string]$AiPath = "",
    [string]$LlamaDir = "",
    [switch]$NoAi,
    # GPU add-on: ggml-cuda.dll plus the NVIDIA CUDA 12/13 runtime (cudart, cuBLAS).
    [switch]$WithCuda,
    [string]$CudaDir = "",
    [switch]$RemoveCuda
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
if (-not (Test-Path -LiteralPath $LexdPath)) {
    throw "Lexicon service not found: $LexdPath (run: cargo build --release -p wubi-lexd --offline)"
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
Write-Host "  Lexd  : $LexdPath"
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
$installedLexd = Join-Path $InstallDir 'wubi-lexd.exe'
Get-Process -Name 'wubi-lexd' -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 200
Install-Binary $LexdPath $installedLexd
Copy-Item -LiteralPath $TablePath -Destination $installedTable -Force
Copy-Item -LiteralPath $RootChartPath -Destination (Join-Path $InstallDir 'wubi-roots.jpg') -Force
Copy-Item -LiteralPath $IconPath -Destination $installedIcon -Force

# ---- AI components (local only; models are never installed, the user picks one in settings) ----
$AiRunName = 'WubiIME.AI'
$RunKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$Runtime12 = @('cudart64_12.dll', 'cublas64_12.dll', 'cublasLt64_12.dll')
$Runtime13 = @('cudart64_13.dll', 'cublas64_13.dll', 'cublasLt64_13.dll')
$GpuFiles = @('ggml-cuda.dll') + $Runtime12 + $Runtime13
if (-not $AiPath) { $AiPath = Join-Path $repoRoot 'target\release\wubi-ai.exe' }
if (-not $LlamaDir) { $LlamaDir = Join-Path $repoRoot 'target\llama-dist\bin\Release' }
$installedAi = Join-Path $InstallDir 'wubi-ai.exe'

function Find-CudaDir {
    # Prefer the matching toolkit, not CUDA_PATH which may be stale.
    if ($CudaMajor -eq 13) {
        $roots = Get-ChildItem Env: | Where-Object Name -Like 'CUDA_PATH_V13_*' |
            Sort-Object { [int]($_.Name.Split('_')[-1]) } -Descending
        foreach ($root in $roots) {
            foreach ($sub in @('bin\x64','bin')) {
                $dir = Join-Path $root.Value $sub
                if (Test-Path -LiteralPath (Join-Path $dir 'cudart64_13.dll')) { return $dir }
            }
        }
        return ''
    }
    $candidates = Get-ChildItem Env: | Where-Object { $_.Name -match '^CUDA_PATH_V12_(\d+)$' } |
        Sort-Object { [int]($_.Name -replace '^CUDA_PATH_V12_', '') } -Descending |
        ForEach-Object { Join-Path $_.Value 'bin' }
    foreach ($dir in $candidates) {
        if (Test-Path -LiteralPath (Join-Path $dir 'cudart64_12.dll')) { return $dir }
    }
    return ''
}

if ($NoAi) {
    Write-Host '  AI    : skipped (-NoAi)'
} elseif (-not (Test-Path -LiteralPath $AiPath) -or -not (Test-Path -LiteralPath (Join-Path $LlamaDir 'llama.dll'))) {
    Write-Warning "AI components not built; skipping them (wubi-ai: $AiPath, llama.cpp DLLs: $LlamaDir)."
} else {
    if ($WithCuda) {
        $backend = Join-Path $LlamaDir 'ggml-cuda.dll'
        if (-not (Test-Path -LiteralPath $backend)) { throw "GPU add-on: missing $backend" }
        # Match the versioned DLL import without loading the backend as administrator.
        $imports = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes((Get-Item -LiteralPath $backend).FullName))
        if ($imports -match 'cublas64_13\.dll') { $CudaMajor = 13; $CudaRuntime = $Runtime13 }
        elseif ($imports -match 'cublas64_12\.dll') { $CudaMajor = 12; $CudaRuntime = $Runtime12 }
        else { throw 'GPU add-on: cannot determine CUDA version from ggml-cuda.dll' }
        $imports = $null
        if (-not $CudaDir) { $CudaDir = Find-CudaDir }
        if (-not $CudaDir) { throw "GPU add-on: pass -CudaDir pointing to a CUDA $CudaMajor runtime directory." }
        foreach ($name in $CudaRuntime) {
            if (-not (Test-Path -LiteralPath (Join-Path $CudaDir $name))) { throw "GPU add-on: $name not found in $CudaDir" }
        }
    }
    # The llama.cpp DLLs need the Visual C++ 2015-2022 runtime (x64).
    foreach ($name in @('msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll', 'vcomp140.dll')) {
        if (-not (Test-Path -LiteralPath (Join-Path $env:SystemRoot "System32\$name"))) {
            Write-Warning "$name is missing: install the Microsoft Visual C++ 2015-2022 Redistributable (x64)."
        }
    }
    # Stop the running AI process so its DLLs can be replaced; it is restarted below.
    Get-Process -Name 'wubi-ai' -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 500
    Write-Host "  AI    : $AiPath"
    Install-Binary $AiPath $installedAi
    Get-ChildItem -LiteralPath $LlamaDir -Filter '*.dll' | Where-Object { $GpuFiles -notcontains $_.Name -and $_.Name -ne 'mtmd.dll' } |
        ForEach-Object { Install-Binary $_.FullName (Join-Path $InstallDir $_.Name) }
    # mtmd.dll may be emitted beside Release rather than with the other llama DLLs.
    $mtmdCandidates = @((Join-Path $LlamaDir 'mtmd.dll'))
    if ((Split-Path -Leaf $LlamaDir) -eq 'Release') {
        $mtmdCandidates += Join-Path (Split-Path -Parent $LlamaDir) 'mtmd.dll'
    } else {
        $mtmdCandidates += Join-Path $LlamaDir 'Release\mtmd.dll'
    }
    $mtmd = $mtmdCandidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    if ($mtmd) { Install-Binary $mtmd (Join-Path $InstallDir 'mtmd.dll') }
    $licenseDir = Join-Path $InstallDir 'licenses'
    New-Item -ItemType Directory -Path $licenseDir -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $repoRoot 'licenses\llama.cpp-LICENSE.txt') -Destination $licenseDir -Force
    if ($WithCuda) {
        Write-Host "  GPU   : ggml-cuda.dll + CUDA runtime from $CudaDir"
        Install-Binary (Join-Path $LlamaDir 'ggml-cuda.dll') (Join-Path $InstallDir 'ggml-cuda.dll')
        foreach ($name in $CudaRuntime) { Install-Binary (Join-Path $CudaDir $name) (Join-Path $InstallDir $name) }
        $root = Split-Path -Parent $CudaDir
        if ((Split-Path -Leaf $CudaDir) -eq 'x64') { $root = Split-Path -Parent $root }
        $eula = Join-Path $root 'EULA.txt'
        if (Test-Path -LiteralPath $eula) {
            Copy-Item -LiteralPath $eula -Destination (Join-Path $licenseDir 'NVIDIA-CUDA-EULA.txt') -Force
        }
    } elseif ($RemoveCuda) {
        foreach ($name in $GpuFiles) {
            $path = Join-Path $InstallDir $name
            if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path -Force }
        }
        Remove-Item -LiteralPath (Join-Path $licenseDir 'NVIDIA-CUDA-EULA.txt') -Force -ErrorAction SilentlyContinue
        Write-Host '  GPU   : add-on removed'
    } elseif (Test-Path -LiteralPath (Join-Path $InstallDir 'ggml-cuda.dll')) {
        Write-Host '  GPU   : add-on already installed; kept (use -RemoveCuda to remove it)'
    } else {
        Write-Host '  GPU   : not installed (CPU only; add -WithCuda for the GPU add-on)'
    }
    # Per-user autostart. The installer runs elevated, but the AI process must run as the
    # normal user: its pipe owner is checked by the IME. explorer.exe starts it unelevated.
    Ensure-Key $RunKey
    Set-ItemProperty -LiteralPath $RunKey -Name $AiRunName -Value "`"$installedAi`""
    Start-Process -FilePath (Join-Path $env:SystemRoot 'explorer.exe') -ArgumentList "`"$installedAi`""
    Write-Host "  Autostart: HKCU Run\$AiRunName (started now)"
}

# Per-user lexicon service. It starts as the normal user through explorer.exe
# (this script is elevated); TSF also starts it on demand and falls back locally.
$LexRunName = 'WubiIME.Lex'
Ensure-Key $RunKey
Set-ItemProperty -LiteralPath $RunKey -Name $LexRunName -Value "`"$installedLexd`""
Start-Process -FilePath (Join-Path $env:SystemRoot 'explorer.exe') -ArgumentList "`"$installedLexd`""
Write-Host "  Autostart: HKCU Run\$LexRunName (started now)"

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
