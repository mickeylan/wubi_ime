# Removes the Mulong Wubi text service registration and installed files.
# Requires an elevated PowerShell session.
[CmdletBinding()]
param(
    [string]$InstallDir = ""
)

$ErrorActionPreference = 'Stop'

$Clsid = '{8e6f4b2c-0d71-4f5a-9b3e-6c2d8a1f5e90}'
# Code points preserve the brand in BOM-less scripts on Windows PowerShell 5.1.
$TipName = -join [char[]](0x7267, 0x9F99, 0x4E94, 0x7B14)  # Mulong Wubi

function Assert-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'uninstall.ps1 must be run from an elevated (Administrator) PowerShell session.'
    }
}

Assert-Administrator
Write-Host "Uninstalling $TipName"

$clsidKey = "HKLM:\SOFTWARE\Classes\CLSID\$Clsid"
$tipKey = "HKLM:\SOFTWARE\Microsoft\CTF\TIP\$Clsid"

# Read the registered DLL location before deleting COM registration. This also
# finds custom installations without requiring the user to repeat the path.
if (-not $InstallDir) {
    $inprocKey = Join-Path $clsidKey 'InprocServer32'
    if (Test-Path -LiteralPath $inprocKey) {
        $registeredDll = (Get-Item -LiteralPath $inprocKey).GetValue('')
        if ($registeredDll) {
            $InstallDir = Split-Path -Parent $registeredDll
        }
    }
    if (-not $InstallDir) {
        $InstallDir = Join-Path $env:ProgramFiles 'WubiIME'
    }
}
$InstallDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($InstallDir)

# AI and lexicon processes: stop them and remove autostart entries before deleting files.
Get-Process -Name 'wubi-ai', 'wubi-lexd' -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
if ((Get-Item -LiteralPath $runKey -ErrorAction SilentlyContinue).GetValue('WubiIME.AI')) {
    Remove-ItemProperty -LiteralPath $runKey -Name 'WubiIME.AI'
    Write-Host 'Removed AI autostart'
}
if ((Get-Item -LiteralPath $runKey -ErrorAction SilentlyContinue).GetValue('WubiIME.Lex')) {
    Remove-ItemProperty -LiteralPath $runKey -Name 'WubiIME.Lex'
    Write-Host 'Removed lexicon service autostart'
}
Start-Sleep -Milliseconds 500

foreach ($key in @($tipKey, $clsidKey)) {
    if (Test-Path -LiteralPath $key) {
        Remove-Item -LiteralPath $key -Recurse -Force
        Write-Host "Removed $key"
    }
}

if (Test-Path -LiteralPath $InstallDir -PathType Container) {
    # Custom directories may contain unrelated files: remove only our payload.
    $aiFiles = @('wubi-ai.exe', 'llama.dll', 'mtmd.dll', 'cudart64_12.dll', 'cublas64_12.dll', 'cublasLt64_12.dll',
        'cudart64_13.dll', 'cublas64_13.dll', 'cublasLt64_13.dll') +
        @(Get-ChildItem -LiteralPath $InstallDir -Filter 'ggml*.dll' -File | ForEach-Object { $_.Name })
    foreach ($name in @('wubi_tsf.dll', 'wubi-settings.exe', 'wubi-lexd.exe', 'wubi.yaml', 'wubi-roots.jpg', 'mulong.ico') + $aiFiles) {
        $path = Join-Path $InstallDir $name
        if (Test-Path -LiteralPath $path -PathType Leaf) {
            Remove-Item -LiteralPath $path -Force
        }
    }
    foreach ($binary in @('wubi_tsf.dll', 'wubi-settings.exe', 'wubi-lexd.exe') + $aiFiles) {
        Get-ChildItem -LiteralPath $InstallDir -Filter "$binary.old-*" -File |
            Remove-Item -Force
    }
    $licenseDir = Join-Path $InstallDir 'licenses'
    foreach ($name in @('llama.cpp-LICENSE.txt', 'NVIDIA-CUDA-EULA.txt')) {
        Remove-Item -LiteralPath (Join-Path $licenseDir $name) -Force -ErrorAction SilentlyContinue
    }
    if ((Test-Path -LiteralPath $licenseDir) -and @(Get-ChildItem -LiteralPath $licenseDir -Force).Count -eq 0) {
        Remove-Item -LiteralPath $licenseDir -Force
    }
    if (@(Get-ChildItem -LiteralPath $InstallDir -Force).Count -eq 0) {
        Remove-Item -LiteralPath $InstallDir -Force
    }
    Write-Host "Removed installed files from $InstallDir"
}

Write-Host "Uninstalled $TipName."
