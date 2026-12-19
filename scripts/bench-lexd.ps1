param(
    [int]$Iterations = 20,
    [int]$Hosts = 4,
    [string]$Table = "",
    [string]$Pinyin = "",
    [string]$WubiLexdProcess = "wubi-lexd",
    [switch]$NoBuild,
    [switch]$NoEnforce
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
Push-Location $Root
try {
    if (-not $NoBuild) {
        & cargo build --release -p wubi-lexd --example bench --offline
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit $LASTEXITCODE" }
    }
    $Bench = Join-Path $Root "target\release\examples\bench.exe"
    if (-not (Test-Path $Bench)) { throw "benchmark binary not found: $Bench" }

    $CommonArgs = @()
    if ($Table) { $CommonArgs += @("--table", $Table) }
    if ($Pinyin) { $CommonArgs += @("--pinyin", $Pinyin) }

    Write-Output "=== release benchmark (iterations=$Iterations) ==="
    $ArgsList = @("--iterations", "$Iterations")
    if (-not $NoEnforce) { $ArgsList += "--enforce" }
    $ArgsList += $CommonArgs
    & $Bench @ArgsList
    if ($LASTEXITCODE -ne 0) { throw "benchmark failed with exit $LASTEXITCODE" }

    Write-Output ""
    Write-Output "=== installed/lexd process memory ==="
    $lexd = Get-Process -Name $WubiLexdProcess -ErrorAction SilentlyContinue
    if ($lexd) {
        foreach ($process in $lexd) {
            $process.Refresh()
            $private = [math]::Round($process.PrivateMemorySize64 / 1MB, 1)
            $working = [math]::Round($process.WorkingSet64 / 1MB, 1)
            Write-Output ("{0} pid={1} private={2} MiB working={3} MiB" -f $process.ProcessName, $process.Id, $private, $working)
        }
    } else {
        Write-Output "no $WubiLexdProcess process is running"
    }

    function Measure-Hold {
        param([string]$Mode, [int]$Count)
        $started = @()
        try {
            for ($i = 0; $i -lt $Count; $i++) {
                $psi = New-Object System.Diagnostics.ProcessStartInfo
                $psi.FileName = $Bench
                $psi.WorkingDirectory = $Root
                $psi.Arguments = (@("--hold", $Mode) + $CommonArgs) -join " "
                $psi.UseShellExecute = $false
                $psi.RedirectStandardOutput = $true
                $psi.CreateNoWindow = $true
                $process = [System.Diagnostics.Process]::Start($psi)
                $started += $process
                $ready = $false
                while ($null -ne ($line = $process.StandardOutput.ReadLine())) {
                    if ($line -eq "READY") { $ready = $true; break }
                }
                if (-not $ready) {
                    throw "hold process for $Mode exited before READY (last line: '$line')"
                }
            }
            Start-Sleep -Milliseconds 250
            $privateTotal = 0.0
            $workingTotal = 0.0
            foreach ($process in $started) {
                $process.Refresh()
                $privateTotal += $process.PrivateMemorySize64
                $workingTotal += $process.WorkingSet64
            }
            $n = $started.Count
            Write-Output ("hold {0}: hosts={1} avg-private={2} MiB total-private={3} MiB avg-working={4} MiB" -f `
                $Mode, $n, ([math]::Round($privateTotal / $n / 1MB, 1)), ([math]::Round($privateTotal / 1MB, 1)), ([math]::Round($workingTotal / $n / 1MB, 1)))
        } finally {
            foreach ($process in $started) {
                try { if (-not $process.HasExited) { $process.Kill() } } catch {}
                try { $process.Dispose() } catch {}
            }
        }
    }

    Write-Output ""
    Write-Output "=== per-host private memory ($Hosts processes) ==="
    Measure-Hold -Mode "local" -Count $Hosts
    Measure-Hold -Mode "service" -Count $Hosts
} finally {
    Pop-Location
}
