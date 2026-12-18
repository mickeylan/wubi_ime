# Stages the Mulong Wubi NSIS payloads and compiles the installer.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File install\nsis\build-installer.ps1 -VerifyOnly
#   powershell -NoProfile -ExecutionPolicy Bypass -File install\nsis\build-installer.ps1 -Makensis <path>\makensis.exe
#
# What it guarantees, in this order, before any compiler runs:
#   * the File directives of the payload manifests are the only source of truth;
#   * no .yaml/.yml/.lex/.gguf/.pdb is ever staged, so a Microsoft code table or a
#     model cannot leak into a release by accident;
#   * the CPU AI files match the manifest exactly (an unlisted backend DLL fails
#     the build instead of shipping silently);
#   * the GPU package includes the CUDA 12 redistributables and comes from the same
#     llama.cpp build as the base package (llama.dll hash equality).
#
# It never installs anything, never writes the registry and never touches an
# existing WubiIME installation. It only writes under <repo>\target\nsis.
#
# ASCII only: Windows PowerShell 5.1 reads a BOM-less UTF-8 script in the ANSI
# code page, which garbles CJK literals.

#requires -Version 5.1
[CmdletBinding()]
param(
    [ValidateSet('base', 'gpu', 'all')]
    [string]$Product = 'all',
    [string]$ReleaseDir = '',
    [string]$BaseAiDir = '',
    [string]$GpuAiDir = '',
    [string]$StageRoot = '',
    [string]$Makensis = '',
    [string]$CudaRoot = $env:CUDA_PATH_V12_2,
    [switch]$VerifyOnly
)

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
if (-not $ReleaseDir) { $ReleaseDir = Join-Path $root 'target\release' }
if (-not $BaseAiDir) { $BaseAiDir = Join-Path $root 'target\llama-dist\bin\Release' }
if (-not $GpuAiDir) { $GpuAiDir = $BaseAiDir }
if (-not $StageRoot) { $StageRoot = Join-Path $root 'target\nsis' }

$stageDir = Join-Path $StageRoot 'stage'
$baseStage = Join-Path $stageDir 'base'
$gpuStage = Join-Path $stageDir 'gpu'
$outDir = Join-Path $StageRoot 'out'
$nsiSource = Join-Path $PSScriptRoot 'mulong-wubi.nsi'

# A payload must be code or documentation. These extensions mean data derived
# from Microsoft's table, a model file, or build metadata.
$forbidden = @('.yaml', '.yml', '.lex', '.gguf', '.pdb', '.lib', '.exp', '.obj', '.ilk')

function Get-PayloadFiles {
    param([string]$Path)
    $names = @()
    foreach ($line in (Get-Content -LiteralPath $Path)) {
        if ($line -match '^\s*File\s+"\$\{PAYLOAD\}\\([^"]+)"\s*$') {
            $names += $Matches[1]
        }
    }
    return $names
}

function Get-WorkspaceVersion {
    param([string]$CargoToml)
    $version = ''
    $inSection = $false
    foreach ($line in (Get-Content -LiteralPath $CargoToml)) {
        if ($line -match '^\s*\[workspace\.package\]') { $inSection = $true; continue }
        if ($line -match '^\s*\[') { $inSection = $false }
        if ($inSection -and $line -match '^\s*version\s*=\s*"([^"]+)"') { $version = $Matches[1] }
    }
    if (-not $version) { throw "cannot read the workspace version from $CargoToml" }
    return $version
}

function Get-Extension {
    param([string]$Name)
    $dot = $Name.LastIndexOf('.')
    if ($dot -lt 0) { return '' }
    return $Name.Substring($dot).ToLowerInvariant()
}

function Assert-CleanTree {
    param([string]$Path)
    foreach ($file in @(Get-ChildItem -LiteralPath $Path -Recurse -File)) {
        $ext = Get-Extension $file.Name
        if ($forbidden -contains $ext) {
            throw "a payload must not contain $ext data: $($file.FullName)"
        }
    }
}

function Copy-PayloadFile {
    param([string]$Source, [string]$Destination)
    $dir = Split-Path -Parent $Destination
    if (-not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    Copy-Item -LiteralPath $Source -Destination $Destination -Force
}

function Resolve-PayloadSource {
    param([string]$Name)
    if (@('wubi_tsf.dll', 'wubi-settings.exe', 'wubi.exe', 'wubi-ai.exe', 'wubi-lexd.exe') -contains $Name) {
        return (Join-Path $ReleaseDir $Name)
    }
    if ($Name -eq 'mulong.ico' -or $Name -eq 'wubi-roots.jpg') {
        return (Join-Path $root ('assets\' + $Name))
    }
    if ($Name -like 'licenses\*') {
        return (Join-Path $root ('licenses\' + (Split-Path -Leaf $Name)))
    }
    return (Join-Path $BaseAiDir $Name)
}

function Resolve-OptionalMtmd {
    $candidates = @((Join-Path $BaseAiDir 'mtmd.dll'))
    if ((Split-Path -Leaf $BaseAiDir) -eq 'Release') {
        $candidates += Join-Path (Split-Path -Parent $BaseAiDir) 'mtmd.dll'
    } else {
        $candidates += Join-Path $BaseAiDir 'Release\mtmd.dll'
    }
    foreach ($candidate in $candidates) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) { return $candidate }
    }
    return ''
}

function Find-Makensis {
    param([string]$Explicit, [string]$Root)
    if ($Explicit) {
        if (Test-Path -LiteralPath $Explicit -PathType Leaf) { return (Resolve-Path -LiteralPath $Explicit).Path }
        throw "makensis not found: $Explicit"
    }
    if ($env:MAKENSIS -and (Test-Path -LiteralPath $env:MAKENSIS -PathType Leaf)) { return $env:MAKENSIS }
    $candidates = @()
    foreach ($dir in ($env:PATH -split ';')) {
        if ($dir) { $candidates += (Join-Path $dir 'makensis.exe') }
    }
    foreach ($key in @(Get-ItemProperty 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*' -ErrorAction SilentlyContinue)) {
        if ($key.DisplayName -like 'Nullsoft Install*' -and $key.InstallLocation) {
            $candidates += Join-Path $key.InstallLocation 'makensis.exe'
        }
    }
    $toolchain = Join-Path $Root 'target\nsis-toolchain'
    if (Test-Path -LiteralPath $toolchain) {
        $candidates += @(Get-ChildItem -LiteralPath $toolchain -Filter 'makensis.exe' -Recurse -File -ErrorAction SilentlyContinue |
            ForEach-Object { $_.FullName })
    }
    foreach ($path in $candidates) {
        if (Test-Path -LiteralPath $path -PathType Leaf) { return $path }
    }
    return ''
}

function Write-Manifest {
    param([string]$Path)
    Write-Host "payload $Path"
    foreach ($file in @(Get-ChildItem -LiteralPath $Path -Recurse -File | Sort-Object FullName)) {
        $relative = $file.FullName.Substring($Path.Length).TrimStart('\')
        $hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
        Write-Host ('  {0,10}  {1}  {2}' -f $file.Length, $hash.Substring(0, 16), $relative)
    }
}

# --- manifest contract ----------------------------------------------------

$baseFiles = @(Get-PayloadFiles (Join-Path $PSScriptRoot 'base-payload.nsh'))
$gpuFiles = @(Get-PayloadFiles (Join-Path $PSScriptRoot 'gpu-payload.nsh'))

if ($baseFiles.Count -eq 0) { throw 'base-payload.nsh has no File directives' }
foreach ($name in @('wubi_tsf.dll', 'wubi-settings.exe', 'wubi.exe', 'wubi-lexd.exe', 'mulong.ico', 'wubi-roots.jpg',
        'wubi-ai.exe', 'llama.dll', 'ggml.dll', 'licenses\llama.cpp-LICENSE.txt',
        'licenses\qingjian-dicts-NOTICE.txt', 'licenses\CC-BY-SA-4.0.txt',
        'licenses\GPL-3.0-or-later.txt', 'licenses\CMUdict-LICENSE.txt',
        'licenses\ESDB-Copyright.txt', 'licenses\CSpell-LICENSE.txt', 'licenses\typos-LICENSE.txt')) {
    if ($baseFiles -notcontains $name) { throw "base-payload.nsh is missing $name" }
}
$expectedGpu = @('ggml-cuda.dll','cudart64_12.dll','cublas64_12.dll','cublasLt64_12.dll','licenses\NVIDIA-CUDA-EULA.txt')
if (Compare-Object $expectedGpu $gpuFiles) { throw 'unexpected CUDA payload' }
if (@($gpuFiles | Where-Object { $baseFiles -contains $_ }).Count) {
    throw 'the base package must not carry the CUDA backend'
}
foreach ($name in ($baseFiles + $gpuFiles)) {
    if ($forbidden -contains (Get-Extension $name)) {
        throw "a payload manifest must not list $name"
    }
}

$version = Get-WorkspaceVersion (Join-Path $root 'Cargo.toml')
Write-Host "Mulong Wubi $version"

# --- staging --------------------------------------------------------------

$wantBase = ($Product -eq 'base' -or $Product -eq 'all')
$wantGpu = ($Product -eq 'gpu' -or $Product -eq 'all')

if ($wantBase) {
    if (-not (Test-Path -LiteralPath $ReleaseDir -PathType Container)) {
        throw "release directory not found: $ReleaseDir (run: cargo build --release -p wubi-tsf -p wubi-cli -p wubi-settings -p wubi-lexd --offline)"
    }
    foreach ($name in @('llama.dll', 'ggml.dll', 'ggml-base.dll')) {
        if (-not (Test-Path -LiteralPath (Join-Path $BaseAiDir $name) -PathType Leaf)) {
            throw "AI runtime not staged: $(Join-Path $BaseAiDir $name)"
        }
    }
    # Every DLL in the AI staging directory must be declared: a new ggml CPU
    # variant is a packaging decision, not something to pick up silently.
    foreach ($dll in @(Get-ChildItem -LiteralPath $BaseAiDir -Filter '*.dll' -File)) {
        if ($baseFiles -notcontains $dll.Name -and @('ggml-cuda.dll', 'mtmd.dll') -notcontains $dll.Name) {
            throw "unlisted DLL $($dll.Name) in $BaseAiDir; add it to install\nsis\base-payload.nsh or remove it from the staging directory"
        }
    }

    if (Test-Path -LiteralPath $baseStage) { Remove-Item -LiteralPath $baseStage -Recurse -Force }
    foreach ($name in $baseFiles) {
        $source = Resolve-PayloadSource $name
        if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw "payload source not found: $source" }
        Copy-PayloadFile $source (Join-Path $baseStage $name)
    }
    $mtmdSource = Resolve-OptionalMtmd
    if ($mtmdSource) { Copy-PayloadFile $mtmdSource (Join-Path $baseStage 'mtmd.dll') }
    Assert-CleanTree $baseStage
}

if ($wantGpu) {
    if (Test-Path -LiteralPath $gpuStage) { Remove-Item -LiteralPath $gpuStage -Recurse -Force }
    foreach ($name in $gpuFiles) {
        if (-not $CudaRoot) { throw 'Pass -CudaRoot <CUDA 12 toolkit root>' }
        $source = switch ($name) {
            'ggml-cuda.dll' { Join-Path $GpuAiDir $name }
            'licenses\NVIDIA-CUDA-EULA.txt' { Join-Path $CudaRoot 'EULA.txt' }
            default { Join-Path $CudaRoot "bin\$name" }
        }
        if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw "payload source not found: $source" }
        Copy-PayloadFile $source (Join-Path $gpuStage $name)
    }
    Assert-CleanTree $gpuStage

    # ggml-cuda.dll is a backend of the llama.dll already installed by the base
    # package: both must come from one llama.cpp build.
    if ($wantBase) {
        foreach ($name in @('llama.dll', 'ggml.dll', 'ggml-base.dll')) {
            $cpu = (Get-FileHash -LiteralPath (Join-Path $BaseAiDir $name) -Algorithm SHA256).Hash
            $gpu = (Get-FileHash -LiteralPath (Join-Path $GpuAiDir $name) -Algorithm SHA256).Hash
            if ($cpu -ne $gpu) {
                throw "llama.cpp build mismatch for ${name}: CPU staging $cpu, GPU staging $gpu; rebuild both from one source tree"
            }
        }
    }
}

if ($wantBase) { Write-Manifest $baseStage }
if ($wantGpu) { Write-Manifest $gpuStage }

if ($VerifyOnly) {
    Write-Host 'VerifyOnly: staging verified; no compiler was run.'
    exit 0
}

# --- compile (never install) ---------------------------------------------

$compiler = Find-Makensis -Explicit $Makensis -Root $root
if (-not $compiler) {
    throw ('makensis was not found. NSIS is not vendored here: extract NSIS 3.10 to ' +
        (Join-Path $root 'target\nsis-toolchain') + ' or pass -Makensis <path to makensis.exe>. ' +
        'Installing NSIS system-wide is a separate decision and this script does not do it.')
}

if (-not (Test-Path -LiteralPath $outDir)) { New-Item -ItemType Directory -Path $outDir -Force | Out-Null }
$abi = (@('llama.dll','ggml.dll','ggml-base.dll') | ForEach-Object { (Get-FileHash (Join-Path $BaseAiDir $_)).Hash }) -join '-'
$common = @('/V2', "/DGGML_ABI=$abi", '/INPUTCHARSET', 'UTF8', "/DPRODUCT_VERSION=$version", "/DINCLUDE_DIR=$PSScriptRoot")

if ($wantBase) {
    $out = Join-Path $outDir "mulong-wubi-$version-setup.exe"
    & $compiler @common "/DPAYLOAD=$baseStage" "/DOUTFILE=$out" '/DWUBI_BASE' $nsiSource
    if ($LASTEXITCODE -ne 0) { throw "makensis failed for the base package (exit $LASTEXITCODE)" }
    if (-not (Test-Path -LiteralPath $out -PathType Leaf)) { throw "makensis did not produce $out" }
    Write-Host ('base package  {0}  {1}' -f (Get-Item -LiteralPath $out).Length, $out)
}

if ($wantGpu) {
    $out = Join-Path $outDir "mulong-wubi-gpu-$version-setup.exe"
    & $compiler @common "/DPAYLOAD=$gpuStage" "/DOUTFILE=$out" '/DWUBI_GPU_ONLY' $nsiSource
    if ($LASTEXITCODE -ne 0) { throw "makensis failed for the GPU package (exit $LASTEXITCODE)" }
    if (-not (Test-Path -LiteralPath $out -PathType Leaf)) { throw "makensis did not produce $out" }
    Write-Host ('gpu package   {0}  {1}' -f (Get-Item -LiteralPath $out).Length, $out)
}

Write-Host 'Compiled only: nothing was installed, no registry key was written.'
