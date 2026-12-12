param(
    [string]$EvidenceDir = (Join-Path (Resolve-Path (Join-Path $PSScriptRoot '..')).Path "local\evidence\dayz-164423-wave13-perf-benchmark-$(Get-Date -Format 'yyyyMMdd')"),
    [string]$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
)

$ErrorActionPreference = 'Stop'

$cargoToml = Join-Path $RepoRoot 'Cargo.toml'
$evDir = [IO.Path]::GetFullPath($EvidenceDir)
$perfJsonPath = Join-Path $evDir 'perf_bench.json'
$perfStderrPath = Join-Path $evDir 'perf_bench-stderr.txt'
$loadJsonPath = Join-Path $evDir 'server_load_bench.json'
$loadStderrPath = Join-Path $evDir 'server_load_bench-stderr.txt'
$wave9JsonPath = Join-Path $evDir 'BENCHMARK_WAVE9.json'
$wave10JsonPath = Join-Path $evDir 'BENCHMARK_WAVE10.json'
$wave11JsonPath = Join-Path $evDir 'BENCHMARK_WAVE11.json'
$wave12JsonPath = Join-Path $evDir 'BENCHMARK_WAVE12.json'
$wave13JsonPath = Join-Path $evDir 'BENCHMARK_WAVE13.json'
$receipt = Join-Path $evDir 'run-receipt.json'

# Strict pre-flight checks: offline benchmark harness must not touch DayZ processes or UDP ports.
if (Test-Path -LiteralPath $evDir) {
    throw "Evidence directory already exists: $evDir"
}
if (-not (Test-Path -LiteralPath $cargoToml -PathType Leaf)) {
    throw "Cargo.toml missing: $cargoToml"
}
if (Get-Process -Name 'DayZServer_x64','DayZ_x64','DayZDiag_x64','dayz-server' -ErrorAction SilentlyContinue) {
    throw 'DayZ or dayz-server process already running'
}
$busy = @(Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -in 29402,29416 })
if ($busy.Count -gt 0) {
    throw 'UDP 29402 or 29416 is already bound'
}

New-Item -Path $evDir -ItemType Directory -Force | Out-Null

function Invoke-CargoExampleJson {
    param(
        [string]$Package,
        [string]$Example,
        [string]$StdoutPath,
        [string]$StderrPath
    )
    $argStr = "run --release --offline --locked -p $Package --example $Example"
    $psi = [Diagnostics.ProcessStartInfo]::new('cargo', $argStr)
    $psi.WorkingDirectory = $RepoRoot
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true

    $proc = [Diagnostics.Process]::Start($psi)
    $outText = $proc.StandardOutput.ReadToEnd()
    $errText = $proc.StandardError.ReadToEnd()
    $proc.WaitForExit()
    $code = $proc.ExitCode
    $proc.Dispose()

    [IO.File]::WriteAllText($StdoutPath, $outText, [Text.UTF8Encoding]::new($false))
    [IO.File]::WriteAllText($StderrPath, $errText, [Text.UTF8Encoding]::new($false))

    if ($code -ne 0) {
        throw "cargo $argStr failed with exit code $code (see $StderrPath)"
    }
    if ([string]::IsNullOrWhiteSpace($outText)) {
        throw "cargo $argStr produced empty stdout"
    }
    $parsed = $outText | ConvertFrom-Json
    return [pscustomobject]@{
        command = "cargo $argStr"
        exitCode = $code
        stdoutPath = $StdoutPath
        stderrPath = $StderrPath
        metrics = $parsed
    }
}

$perfResult = $null
$loadResult = $null
$failure = $null
$sw = [Diagnostics.Stopwatch]::StartNew()

try {
    $perfResult = Invoke-CargoExampleJson -Package 'dayz-world' -Example 'perf_bench' -StdoutPath $perfJsonPath -StderrPath $perfStderrPath
    Write-Output "Completed dayz-world perf_bench at $([math]::Round($sw.Elapsed.TotalSeconds, 2))s"

    $loadResult = Invoke-CargoExampleJson -Package 'dayz-bootstrap' -Example 'server_load_bench' -StdoutPath $loadJsonPath -StderrPath $loadStderrPath
    Write-Output "Completed dayz-bootstrap server_load_bench at $([math]::Round($sw.Elapsed.TotalSeconds, 2))s"

    $wave9Doc = [pscustomobject]@{
        wave = 'wave9'
        profile = 'release'
        dayz_world_perf_bench = $perfResult.metrics
        dayz_bootstrap_server_load_bench = $loadResult.metrics
    }
    [IO.File]::WriteAllText($wave9JsonPath, ($wave9Doc | ConvertTo-Json -Depth 12) + "`n", [Text.UTF8Encoding]::new($false))

    $wave10Doc = [pscustomobject]@{
        wave = 'wave10'
        profile = 'release'
        dayz_world_perf_bench = $perfResult.metrics
        dayz_bootstrap_server_load_bench = $loadResult.metrics
    }
    [IO.File]::WriteAllText($wave10JsonPath, ($wave10Doc | ConvertTo-Json -Depth 12) + "`n", [Text.UTF8Encoding]::new($false))

    $wave11Doc = [pscustomobject]@{
        wave = 'wave11'
        profile = 'release'
        dayz_world_perf_bench = $perfResult.metrics
        dayz_bootstrap_server_load_bench = $loadResult.metrics
    }
    [IO.File]::WriteAllText($wave11JsonPath, ($wave11Doc | ConvertTo-Json -Depth 12) + "`n", [Text.UTF8Encoding]::new($false))

    $wave12Doc = [pscustomobject]@{
        wave = 'wave12'
        profile = 'release'
        dayz_world_perf_bench = $perfResult.metrics
        dayz_bootstrap_server_load_bench = $loadResult.metrics
    }
    [IO.File]::WriteAllText($wave12JsonPath, ($wave12Doc | ConvertTo-Json -Depth 12) + "`n", [Text.UTF8Encoding]::new($false))

    $wave13Doc = [pscustomobject]@{
        wave = 'wave13'
        profile = 'release'
        dayz_world_perf_bench = $perfResult.metrics
        dayz_bootstrap_server_load_bench = $loadResult.metrics
    }
    [IO.File]::WriteAllText($wave13JsonPath, ($wave13Doc | ConvertTo-Json -Depth 12) + "`n", [Text.UTF8Encoding]::new($false))
} catch {
    $failure = $_.Exception.Message
} finally {
    $remProcs = @(Get-Process -Name 'DayZServer_x64','DayZ_x64','DayZDiag_x64','dayz-server' -ErrorAction SilentlyContinue | ForEach-Object { "$($_.Name):$($_.Id)" })
    $remUdp = @(Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -in 29402,29416,29417 } | ForEach-Object { "$($_.LocalAddress):$($_.LocalPort):$($_.OwningProcess)" })

    $doc = [pscustomobject]@{
        stage = 'wave13-perf-benchmark'
        perfBench = $perfResult
        serverLoadBench = $loadResult
        wave9SummaryPath = $wave9JsonPath
        wave10SummaryPath = $wave10JsonPath
        wave11SummaryPath = $wave11JsonPath
        wave12SummaryPath = $wave12JsonPath
        wave13SummaryPath = $wave13JsonPath
        remainingProcesses = $remProcs
        remainingUdp29402Or29416 = $remUdp
        elapsedSeconds = [math]::Round($sw.Elapsed.TotalSeconds, 2)
        failure = $failure
    }
    [IO.File]::WriteAllText($receipt, ($doc | ConvertTo-Json -Depth 10) + "`n", [Text.UTF8Encoding]::new($false))
    Write-Output ($doc | ConvertTo-Json -Compress -Depth 6)
}

$receiptOk = (Test-Path -LiteralPath $receipt -PathType Leaf) -and ((Get-Item -LiteralPath $receipt).Length -gt 0)
if (-not $receiptOk -or $failure -or $null -eq $perfResult -or $null -eq $loadResult -or $remProcs.Count -gt 0 -or $remUdp.Count -gt 0) {
    exit 1
}
