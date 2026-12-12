param(
    [string]$EvidenceDir = (Join-Path (Resolve-Path (Join-Path $PSScriptRoot '..')).Path 'local\evidence\'),
    [string]$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path,
    [string]$ServerRoot = 'C:\Program Files (x86)\Steam\steamapps\common\DayZServer',
    [string]$ClientDir = 'C:\Program Files (x86)\Steam\steamapps\common\DayZ'
)

$ErrorActionPreference = 'Stop'

$clientExe = Join-Path $ClientDir 'DayZ_x64.exe'
$rustExe = Join-Path $RepoRoot 'target\debug\dayz-server.exe'
$probeExe = Join-Path $RepoRoot 'target\debug\dayz-query-probe.exe'
$fixture = Join-Path $RepoRoot 'local\stage2-164423-20261206\reviewed-query-info-164423.bin'

$evDir = [IO.Path]::GetFullPath($EvidenceDir)
$clientProfiles = Join-Path $evDir 'client-profiles'
$report = Join-Path $evDir 'rust-report.jsonl'
$readyProbe = Join-Path $evDir 'rust-ready-probe.json'
$receipt = Join-Path $evDir 'run-receipt.json'
$appIdFile = Join-Path $evDir 'steam_appid.txt'

# Strict pre-flight checks before creating any directories or launching processes.
if (Test-Path -LiteralPath $evDir) {
    throw "Evidence directory already exists: $evDir"
}
foreach ($reqPath in @($rustExe, $probeExe, $clientExe, $ServerRoot, $fixture)) {
    if (-not (Test-Path -LiteralPath $reqPath)) {
        throw "Required path missing: $reqPath"
    }
}
if (Get-Process -Name 'DayZServer_x64','DayZ_x64','DayZDiag_x64','dayz-server' -ErrorAction SilentlyContinue) {
    throw 'DayZ or dayz-server process already running'
}
$busy = @(Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -in 29402,29416 })
if ($busy.Count -gt 0) {
    throw 'UDP 29402 or 29416 is already bound'
}

New-Item -Path $evDir -ItemType Directory -Force | Out-Null
New-Item -Path $clientProfiles -ItemType Directory -Force | Out-Null
[IO.File]::WriteAllText($appIdFile, "221100`n", [Text.UTF8Encoding]::new($false))

$rustHash = (Get-FileHash -LiteralPath $rustExe -Algorithm SHA256).Hash.ToLower()
$clientHash = (Get-FileHash -LiteralPath $clientExe -Algorithm SHA256).Hash.ToLower()
$fixtureHash = (Get-FileHash -LiteralPath $fixture -Algorithm SHA256).Hash.ToLower()

function Read-FirstLineShared {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $null }
    try {
        $fs = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite)
        try {
            $sr = [IO.StreamReader]::new($fs, [Text.UTF8Encoding]::UTF8)
            try { return $sr.ReadLine() } finally { $sr.Dispose() }
        } finally { $fs.Dispose() }
    } catch { return $null }
}

$rustChild = $null
$clientChild = $null
$rustPid = $null
$clientPid = $null
$rustStartedUtc = $null
$clientStartedUtc = $null
$ready = $false
$clientLaunched = $false
$rustForced = $false
$clientForced = $false
$rustExitCode = $null
$clientExitCode = $null
$failure = $null
$sw = [Diagnostics.Stopwatch]::StartNew()

try {
    $rustArgs = ('observe "{0}" 120 "{1}" "{2}" --steam-auth' -f $ServerRoot, $fixture, $report)
    $rustChild = Start-Process -FilePath $rustExe -ArgumentList $rustArgs -WorkingDirectory $evDir -WindowStyle Hidden -PassThru `
        -RedirectStandardOutput (Join-Path $evDir 'rust-stdout.txt') `
        -RedirectStandardError (Join-Path $evDir 'rust-stderr.txt')
    $null = $rustChild.Handle
    $rustPid = $rustChild.Id
    $rustStartedUtc = $rustChild.StartTime.ToUniversalTime().ToString('o')
    Write-Output "Started dayz-server (observe 120s --steam-auth) PID=$rustPid"

    while (-not $rustChild.HasExited -and $sw.Elapsed.TotalSeconds -lt 45) {
        $line1 = Read-FirstLineShared -Path $report
        if ($line1) {
            try {
                $start = $line1 | ConvertFrom-Json
            } catch {
                $start = $null
            }
            $eps = @(Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object { $_.OwningProcess -eq $rustPid })
            $g = @($eps | Where-Object { $_.LocalAddress -eq '127.0.0.1' -and $_.LocalPort -eq 29402 })
            $q = @($eps | Where-Object { $_.LocalAddress -eq '127.0.0.1' -and $_.LocalPort -eq 29416 })
            if ($null -ne $start -and $start.mode -eq 'diagnostic_observe' -and $start.process_id -eq $rustPid -and $start.diagnostic_input_ready -eq $true -and $g.Count -eq 1 -and $q.Count -eq 1) {
                $pInfo = [Diagnostics.ProcessStartInfo]::new($probeExe, '127.0.0.1:29416 2000')
                $pInfo.UseShellExecute = $false
                $pInfo.RedirectStandardOutput = $true
                $pInfo.RedirectStandardError = $true
                $p = [Diagnostics.Process]::Start($pInfo)
                $outText = $p.StandardOutput.ReadToEnd()
                $null = $p.StandardError.ReadToEnd()
                $p.WaitForExit()
                $pCode = $p.ExitCode
                $p.Dispose()
                if ($pCode -eq 0 -and $outText -match 'Rust pre-admission diagnostic') {
                    [IO.File]::WriteAllText($readyProbe, $outText, [Text.UTF8Encoding]::new($false))
                    $ready = $true
                    Write-Output "Rust ready & A2S_INFO verified at $([math]::Round($sw.Elapsed.TotalSeconds, 2))s"
                    break
                }
            }
        }
        Start-Sleep -Milliseconds 350
    }
    if (-not $ready) {
        $codeInfo = if ($rustChild.HasExited) { $rustChild.ExitCode } else { 'running' }
        throw "dayz-server failed readiness within 45s (exited=$($rustChild.HasExited) code=$codeInfo)"
    }

    $clientArgs = ('-connect=127.0.0.1:29402:29416 -port=29402 -nosplash -nopause -window "-profiles={0}"' -f $clientProfiles)
    $clientChild = Start-Process -FilePath $clientExe -ArgumentList $clientArgs -WorkingDirectory $ClientDir -PassThru `
        -RedirectStandardOutput (Join-Path $evDir 'client-stdout.txt') `
        -RedirectStandardError (Join-Path $evDir 'client-stderr.txt')
    $null = $clientChild.Handle
    $clientPid = $clientChild.Id
    $clientStartedUtc = $clientChild.StartTime.ToUniversalTime().ToString('o')
    $clientLaunched = $true
    $clientLaunchElapsed = $sw.Elapsed.TotalSeconds
    Write-Output "Started DayZ_x64 client PID=$clientPid at $([math]::Round($clientLaunchElapsed, 2))s"

    # Run up to 90s client window inside the 140s hard bound (stopping client before the 120s server timer).
    while (-not $rustChild.HasExited -and ($sw.Elapsed.TotalSeconds - $clientLaunchElapsed) -lt 90 -and $sw.Elapsed.TotalSeconds -lt 115) {
        Start-Sleep -Milliseconds 500
    }

    if (-not $clientChild.HasExited) {
        $clientForced = $true
        Stop-Process -Id $clientPid -Force -ErrorAction SilentlyContinue
        $null = $clientChild.WaitForExit(15000)
    }
    if ($clientChild.HasExited) { $clientExitCode = $clientChild.ExitCode }
    Write-Output "Client PID=$clientPid stopped (forced=$clientForced exitCode=$clientExitCode) at $([math]::Round($sw.Elapsed.TotalSeconds, 2))s"

    while (-not $rustChild.HasExited -and $sw.Elapsed.TotalSeconds -lt 140) {
        Start-Sleep -Milliseconds 500
    }
    if (-not $rustChild.HasExited) {
        throw 'dayz-server missed its cooperative shutdown deadline (140s)'
    }
} catch {
    $failure = $_.Exception.Message
} finally {
    if ($null -ne $clientChild) {
        if (-not $clientChild.HasExited) {
            $clientForced = $true
            Stop-Process -Id $clientPid -Force -ErrorAction SilentlyContinue
        }
        $clientExited = $clientChild.WaitForExit(15000)
        if ($clientExited -and $null -eq $clientExitCode) { $clientExitCode = $clientChild.ExitCode }
        $clientChild.Dispose()
    }
    if ($null -ne $rustChild) {
        if (-not $rustChild.HasExited) {
            $rustForced = $true
            Stop-Process -Id $rustPid -Force -ErrorAction SilentlyContinue
        }
        $rustExited = $rustChild.WaitForExit(15000)
        if ($rustExited) { $rustExitCode = $rustChild.ExitCode }
        $rustChild.Dispose()
    }
    Start-Sleep -Milliseconds 500
    $remProcs = @(Get-Process -Name 'DayZServer_x64','DayZ_x64','DayZDiag_x64','dayz-server' -ErrorAction SilentlyContinue | ForEach-Object { "$($_.Name):$($_.Id)" })
    $remUdp = @(Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -in 29402,29416 } | ForEach-Object { "$($_.LocalAddress):$($_.LocalPort):$($_.OwningProcess)" })

    $doc = [pscustomobject]@{
        stage = 'stage5-spawn-164423-loopback'
        rust = [pscustomobject]@{
            pid = $rustPid
            startedUtc = $rustStartedUtc
            sha256 = $rustHash
            ready = $ready
            forced = $rustForced
            exitCode = $rustExitCode
        }
        client = [pscustomobject]@{
            launched = $clientLaunched
            pid = $clientPid
            startedUtc = $clientStartedUtc
            sha256 = $clientHash
            forced = $clientForced
            exitCode = $clientExitCode
        }
        fixtureSha256 = $fixtureHash
        remainingProcesses = $remProcs
        remainingUdp29402Or29416 = $remUdp
        elapsedSeconds = [math]::Round($sw.Elapsed.TotalSeconds, 2)
        failure = $failure
    }
    [IO.File]::WriteAllText($receipt, ($doc | ConvertTo-Json -Depth 4) + "`n", [Text.UTF8Encoding]::new($false))
    Write-Output ($doc | ConvertTo-Json -Compress -Depth 4)
}

if ($failure -or $rustExitCode -ne 0 -or $remProcs.Count -gt 0 -or $remUdp.Count -gt 0) {
    exit 1
}
