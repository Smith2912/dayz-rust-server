param(
    [string]$EvidenceDir = ((Join-Path (Resolve-Path (Join-Path $PSScriptRoot '..')).Path 'local\evidence\') -f (Get-Date -Format 'yyyyMMdd')),
    [string]$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path,
    [string]$TestName = 'long_soak_120_peers_1000_ticks'
)

$ErrorActionPreference = 'Stop'

$cargoToml = Join-Path $RepoRoot 'Cargo.toml'
$evDir = [IO.Path]::GetFullPath($EvidenceDir)
$stdoutPath = Join-Path $evDir 'long-soak-stdout.txt'
$stderrPath = Join-Path $evDir 'long-soak-stderr.txt'
$summaryPath = Join-Path $evDir 'SUMMARY.json'

# Strict pre-flight checks: offline long-soak harness must not touch DayZ processes or UDP ports.
if (Test-Path -LiteralPath $evDir) {
    throw "Evidence directory already exists: $evDir"
}
if (-not (Test-Path -LiteralPath $cargoToml -PathType Leaf)) {
    throw "Cargo.toml missing: $cargoToml"
}
if (Get-Process -Name 'DayZServer_x64','DayZ_x64','DayZDiag_x64','dayz-server' -ErrorAction SilentlyContinue) {
    throw 'DayZ or dayz-server process already running'
}
$busy = @(Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -in 29402,29416,29417 })
if ($busy.Count -gt 0) {
    throw 'UDP 29402, 29416, or 29417 is already bound'
}

New-Item -Path $evDir -ItemType Directory -Force | Out-Null

$cargoArgs = "test --release --offline --locked -p dayz-bootstrap --bin dayz-server -- --ignored $TestName --nocapture"
$cargoExitCode = $null
$parsedTelemetry = @()
$rssSamples = [System.Collections.Generic.List[object]]::new()
$rssFlatness = $null
$failure = $null
$proc = $null
$sw = [Diagnostics.Stopwatch]::StartNew()

try {
    $proc = Start-Process -FilePath 'cargo' -ArgumentList $cargoArgs -WorkingDirectory $RepoRoot -WindowStyle Hidden -PassThru `
        -RedirectStandardOutput $stdoutPath `
        -RedirectStandardError $stderrPath
    $null = $proc.Handle

    while (-not $proc.HasExited) {
        try {
            $children = @(Get-CimInstance -ClassName Win32_Process -Filter ("ParentProcessId = {0}" -f $proc.Id) -ErrorAction SilentlyContinue)
            foreach ($child in $children) {
                $pObj = Get-Process -Id $child.ProcessId -ErrorAction SilentlyContinue
                if ($null -ne $pObj) {
                    $rssSamples.Add([pscustomobject]@{
                        elapsedSeconds = [math]::Round($sw.Elapsed.TotalSeconds, 2)
                        processName = $pObj.Name
                        pid = $pObj.Id
                        workingSetBytes = $pObj.WorkingSet64
                        privateBytes = $pObj.PrivateMemorySize64
                    })
                }
            }
        } catch { }
        Start-Sleep -Milliseconds 500
    }
    $proc.WaitForExit()
    $cargoExitCode = $proc.ExitCode
    $proc.Dispose()
    $proc = $null

    $outText = if (Test-Path -LiteralPath $stdoutPath -PathType Leaf) { [IO.File]::ReadAllText($stdoutPath, [Text.UTF8Encoding]::UTF8) } else { '' }
    $lines = $outText -split "`r?`n"
    $telemetryList = [System.Collections.Generic.List[object]]::new()
    foreach ($line in $lines) {
        $trimmed = $line.Trim()
        if ($trimmed.StartsWith('{') -and $trimmed.EndsWith('}')) {
            try {
                $obj = $trimmed | ConvertFrom-Json
                if ($null -ne $obj) {
                    $telemetryList.Add($obj)
                }
            } catch { }
        }
    }
    $parsedTelemetry = $telemetryList.ToArray()

    $testRunnerSamples = @($rssSamples | Where-Object { $_.processName -like 'dayz_server*' -or $_.processName -like 'dayz-server*' })
    if ($testRunnerSamples.Count -eq 0) {
        $testRunnerSamples = @($rssSamples)
    }
    if ($testRunnerSamples.Count -gt 0) {
        $firstWs = [int64]$testRunnerSamples[0].workingSetBytes
        $lastWs = [int64]$testRunnerSamples[$testRunnerSamples.Count - 1].workingSetBytes
        $peakWs = [int64](($testRunnerSamples | Measure-Object -Property workingSetBytes -Maximum).Maximum)
        $minWs = [int64](($testRunnerSamples | Measure-Object -Property workingSetBytes -Minimum).Minimum)
        $rssFlatness = [pscustomobject]@{
            sampleCount = $testRunnerSamples.Count
            firstWorkingSetBytes = $firstWs
            lastWorkingSetBytes = $lastWs
            minWorkingSetBytes = $minWs
            peakWorkingSetBytes = $peakWs
            deltaBytes = ($lastWs - $firstWs)
            growthRatio = $(if ($firstWs -gt 0) { [math]::Round(($lastWs / [double]$firstWs), 4) } else { $null })
        }
    }

    if ($cargoExitCode -ne 0) {
        throw "cargo $cargoArgs failed with exit code $cargoExitCode (see $stderrPath)"
    }
    if ($outText -notmatch 'test result: ok\.' -or $outText -match '0 passed;') {
        throw "Long-soak test '$TestName' did not report a passing test run in $stdoutPath"
    }
    if ($parsedTelemetry.Count -eq 0) {
        throw "Expected at least one JSON soak telemetry record in $stdoutPath"
    }
} catch {
    $failure = $_.Exception.Message
} finally {
    if ($null -ne $proc) {
        if (-not $proc.HasExited) {
            Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
        }
        $null = $proc.WaitForExit(15000)
        $proc.Dispose()
    }
    $remProcs = @(Get-Process -Name 'DayZServer_x64','DayZ_x64','DayZDiag_x64','dayz-server' -ErrorAction SilentlyContinue | ForEach-Object { "$($_.Name):$($_.Id)" })
    $remUdp = @(Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -in 29402,29416,29417 } | ForEach-Object { "$($_.LocalAddress):$($_.LocalPort):$($_.OwningProcess)" })

    $doc = [pscustomobject]@{
        stage = 'wave9-long-soak'
        testName = $TestName
        command = "cargo $cargoArgs"
        exitCode = $cargoExitCode
        passed = ($null -eq $failure -and $cargoExitCode -eq 0)
        stdoutPath = $stdoutPath
        stderrPath = $stderrPath
        soakTelemetry = $parsedTelemetry
        workingSetFlatness = $rssFlatness
        rssSamples = @($rssSamples.ToArray())
        remainingProcesses = $remProcs
        remainingUdpPorts = $remUdp
        elapsedSeconds = [math]::Round($sw.Elapsed.TotalSeconds, 2)
        failure = $failure
    }
    [IO.File]::WriteAllText($summaryPath, ($doc | ConvertTo-Json -Depth 10) + "`n", [Text.UTF8Encoding]::new($false))
    Write-Output ($doc | ConvertTo-Json -Compress -Depth 6)
}

$summaryOk = (Test-Path -LiteralPath $summaryPath -PathType Leaf) -and ((Get-Item -LiteralPath $summaryPath).Length -gt 0)
if (-not $summaryOk -or $failure -or $cargoExitCode -ne 0 -or $parsedTelemetry.Count -eq 0 -or $remProcs.Count -gt 0 -or $remUdp.Count -gt 0) {
    exit 1
}
