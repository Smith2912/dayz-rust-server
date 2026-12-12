param(
    [string]$EvidenceDir = ((Join-Path (Resolve-Path (Join-Path $PSScriptRoot '..')).Path 'local\evidence\') -f (Get-Date -Format 'yyyyMMdd')),
    [string]$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path,
    [string]$ServerRoot = 'C:\Program Files (x86)\Steam\steamapps\common\DayZServer',
    [string]$ClientDir = 'C:\Program Files (x86)\Steam\steamapps\common\DayZ',
    [string]$BindIp = '127.0.0.1',
    [int]$Port = 29402,
    [int]$QueryPort = 29416,
    [int]$SyntheticPeers = 1,
    [int]$DurationSeconds = 110
)

$ErrorActionPreference = 'Stop'

$clientExe = Join-Path $ClientDir 'DayZ_x64.exe'
$rustExe = Join-Path $RepoRoot 'target\release\dayz-server.exe'
$probeExe = Join-Path $RepoRoot 'target\release\dayz-query-probe.exe'
if (-not (Test-Path -LiteralPath $probeExe -PathType Leaf)) {
    $probeExe = Join-Path $RepoRoot 'target\debug\dayz-query-probe.exe'
}
$keysDir = Join-Path $ServerRoot 'keys'

$evDir = [IO.Path]::GetFullPath($EvidenceDir)
$clientProfiles = Join-Path $evDir 'client-profiles'
$serverProfiles = Join-Path $evDir 'server-profiles'
$persistenceDir = Join-Path $evDir 'storage_1'
$playersBinPath = Join-Path $persistenceDir 'players.bin'
$worldObjectsBinPath = Join-Path $persistenceDir 'world_objects.bin'
$cfgPath = Join-Path $evDir 'serverDZ.cfg'
$rustStdout = Join-Path $evDir 'rust-stdout.txt'
$rustStderr = Join-Path $evDir 'rust-stderr.txt'
$readyProbe = Join-Path $evDir 'rust-ready-probe.json'
$summaryPath = Join-Path $evDir 'SUMMARY.json'
$receiptPath = Join-Path $evDir 'run-receipt.json'
$appIdFile = Join-Path $evDir 'steam_appid.txt'

# Strict pre-flight checks before creating directories or launching processes.
if (Test-Path -LiteralPath $evDir) {
    throw "Evidence directory already exists: $evDir"
}
foreach ($reqPath in @($rustExe, $probeExe, $clientExe, $ServerRoot, $keysDir)) {
    if (-not (Test-Path -LiteralPath $reqPath)) {
        throw "Required path missing: $reqPath"
    }
}
if (Get-Process -Name 'DayZServer_x64','DayZ_x64','DayZDiag_x64','dayz-server' -ErrorAction SilentlyContinue) {
    throw 'DayZ or dayz-server process already running'
}
$busy = @(Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -in $Port,$QueryPort })
if ($busy.Count -gt 0) {
    throw "UDP $Port or $QueryPort is already bound"
}

New-Item -Path $evDir -ItemType Directory -Force | Out-Null
New-Item -Path $clientProfiles -ItemType Directory -Force | Out-Null
New-Item -Path $serverProfiles -ItemType Directory -Force | Out-Null
New-Item -Path $persistenceDir -ItemType Directory -Force | Out-Null
[IO.File]::WriteAllText($appIdFile, "221100`n", [Text.UTF8Encoding]::new($false))

$serverCfgText = @"
hostname = "Rust DayZ Stage 11 Combat (Loopback)";
password = "";
passwordAdmin = "";
description = "Stage 11 infected creature visibility, combat, damage, death, and respawn loopback";
enableWhitelist = 0;
maxPlayers = 8;
verifySignatures = 2;
forceSameBuild = 1;
disableVoN = 0;
vonCodecQuality = 20;
shardId = "123abc";
thirdPersonView = 1;
disableCrosshair = 0;
disablePersonalLight = 1;
lightingConfig = 0;
serverTime = "SystemTime";
serverTimeAcceleration = 1;
serverNightTimeAcceleration = 1;
serverTimePersistent = 0;
guaranteedUpdates = 1;
loginQueueConcurrentPlayers = 5;
loginQueueMaxPlayers = 500;
instanceId = 1;
storageAutoFix = 1;

class Missions
{
    class DayZ
    {
        template = "dayzOffline.chernarusplus";
    };
};
"@
[IO.File]::WriteAllText($cfgPath, $serverCfgText.Replace("`r`n", "`n"), [Text.UTF8Encoding]::new($false))

$rustHash = (Get-FileHash -LiteralPath $rustExe -Algorithm SHA256).Hash.ToLower()
$clientHash = (Get-FileHash -LiteralPath $clientExe -Algorithm SHA256).Hash.ToLower()
$cfgHash = (Get-FileHash -LiteralPath $cfgPath -Algorithm SHA256).Hash.ToLower()

function Read-SharedLines {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return @() }
    try {
        $fs = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite)
        try {
            $sr = [IO.StreamReader]::new($fs, [Text.UTF8Encoding]::UTF8)
            try {
                $lines = [System.Collections.Generic.List[string]]::new()
                while ($null -ne ($line = $sr.ReadLine())) {
                    $lines.Add($line)
                }
                return $lines.ToArray()
            } finally { $sr.Dispose() }
        } finally { $fs.Dispose() }
    } catch { return @() }
}

function Get-OptionalPropValue {
    param(
        [psobject]$Obj,
        [string]$Name
    )
    if ($null -eq $Obj) { return $null }
    $prop = $Obj.PSObject.Properties[$Name]
    if ($null -eq $prop) { return $null }
    return $prop.Value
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
$probeSummary = $null
$dedicatedStoppedSummary = $null
$persistenceFiles = @()
$playersBinBytes = 0
$worldObjectsBinBytes = 0
$clientLogSummary = $null
$failure = $null
$sw = [Diagnostics.Stopwatch]::StartNew()

try {
    $rustArgs = @(
        'run'
        ('-config="{0}"' -f $cfgPath)
        ('-port={0}' -f $Port)
        ('--query-port={0}' -f $QueryPort)
        ('--bind-ip={0}' -f $BindIp)
        ('-profiles="{0}"' -f $serverProfiles)
        ('--persistence-dir="{0}"' -f $persistenceDir)
        '--verify-signatures=2'
        '--steam-auth'
        ('--synthetic-peers={0}' -f $SyntheticPeers)
        ('--duration-seconds={0}' -f $DurationSeconds)
        ('--server-root="{0}"' -f $ServerRoot)
    ) -join ' '

    $rustChild = Start-Process -FilePath $rustExe -ArgumentList $rustArgs -WorkingDirectory $evDir -WindowStyle Hidden -PassThru `
        -RedirectStandardOutput $rustStdout `
        -RedirectStandardError $rustStderr
    $null = $rustChild.Handle
    $rustPid = $rustChild.Id
    $rustStartedUtc = $rustChild.StartTime.ToUniversalTime().ToString('o')
    Write-Output "Started release dayz-server (run --verify-signatures=2 --synthetic-peers=$SyntheticPeers --duration-seconds=$DurationSeconds --steam-auth) PID=$rustPid"

    while (-not $rustChild.HasExited -and $sw.Elapsed.TotalSeconds -lt 45) {
        $eps = @(Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object { $_.OwningProcess -eq $rustPid })
        $g = @($eps | Where-Object { $_.LocalAddress -eq $BindIp -and $_.LocalPort -eq $Port })
        $q = @($eps | Where-Object { $_.LocalAddress -eq $BindIp -and $_.LocalPort -eq $QueryPort })

        if ($g.Count -eq 1 -and $q.Count -eq 1) {
            $stdoutLines = @(Read-SharedLines -Path $rustStdout)
            $jsonIdentityOk = ($stdoutLines.Count -eq 0)
            foreach ($line in $stdoutLines) {
                $trimmed = $line.Trim()
                if ($trimmed.StartsWith('{')) {
                    try {
                        $rec = $trimmed | ConvertFrom-Json
                        if ($null -eq $rec.process_id -or $rec.process_id -eq $rustPid) {
                            $jsonIdentityOk = $true
                        } else {
                            $jsonIdentityOk = $false
                        }
                    } catch { }
                    break
                } else {
                    $jsonIdentityOk = $true
                }
            }

            if ($jsonIdentityOk) {
                $pInfo = [Diagnostics.ProcessStartInfo]::new($probeExe, ("{0}:{1} 2000" -f $BindIp, $QueryPort))
                $pInfo.UseShellExecute = $false
                $pInfo.RedirectStandardOutput = $true
                $pInfo.RedirectStandardError = $true
                $p = [Diagnostics.Process]::Start($pInfo)
                $outText = $p.StandardOutput.ReadToEnd()
                $null = $p.StandardError.ReadToEnd()
                $p.WaitForExit()
                $pCode = $p.ExitCode
                $p.Dispose()

                if ($pCode -eq 0 -and -not [string]::IsNullOrWhiteSpace($outText)) {
                    try {
                        $probeJson = $outText | ConvertFrom-Json
                    } catch {
                        $probeJson = $null
                    }
                    if ($null -ne $probeJson -and $null -ne $probeJson.result -and $null -ne $probeJson.result.info -and -not [string]::IsNullOrWhiteSpace([string]$probeJson.result.info.name)) {
                        [IO.File]::WriteAllText($readyProbe, $outText, [Text.UTF8Encoding]::new($false))
                        $probeSummary = [pscustomobject]@{
                            name = $probeJson.result.info.name
                            map = $probeJson.result.info.map
                            players = $probeJson.result.info.players
                            maxPlayers = $probeJson.result.info.max_players
                            version = $probeJson.result.info.version
                            connectHint = $probeJson.result.connect_address_hint
                        }
                        $ready = $true
                        Write-Output "Release server ready & A2S_INFO verified at $([math]::Round($sw.Elapsed.TotalSeconds, 2))s (name='$($probeSummary.name)')"
                        break
                    }
                }
            }
        }
        Start-Sleep -Milliseconds 350
    }
    if (-not $ready) {
        $codeInfo = if ($rustChild.HasExited) { $rustChild.ExitCode } else { 'running' }
        throw "dayz-server run failed readiness/A2S_INFO within 45s (exited=$($rustChild.HasExited) code=$codeInfo)"
    }

    $clientArgs = ('-connect={0}:{1}:{2} -port={1} -nosplash -nopause -window "-profiles={3}"' -f $BindIp, $Port, $QueryPort, $clientProfiles)
    $clientChild = Start-Process -FilePath $clientExe -ArgumentList $clientArgs -WorkingDirectory $ClientDir -PassThru `
        -RedirectStandardOutput (Join-Path $evDir 'client-stdout.txt') `
        -RedirectStandardError (Join-Path $evDir 'client-stderr.txt')
    $null = $clientChild.Handle
    $clientPid = $clientChild.Id
    $clientStartedUtc = $clientChild.StartTime.ToUniversalTime().ToString('o')
    $clientLaunched = $true
    $clientLaunchElapsed = $sw.Elapsed.TotalSeconds
    Write-Output "Started DayZ_x64 client PID=$clientPid at $([math]::Round($clientLaunchElapsed, 2))s"

    $clientHardCap = [math]::Max(15, $DurationSeconds - 10)
    while (-not $rustChild.HasExited -and ($sw.Elapsed.TotalSeconds - $clientLaunchElapsed) -lt 80 -and $sw.Elapsed.TotalSeconds -lt $clientHardCap) {
        Start-Sleep -Milliseconds 500
    }

    if (-not $clientChild.HasExited) {
        $clientForced = $true
        Stop-Process -Id $clientPid -Force -ErrorAction SilentlyContinue
        $null = $clientChild.WaitForExit(15000)
    }
    if ($clientChild.HasExited) { $clientExitCode = $clientChild.ExitCode }
    Write-Output "Client PID=$clientPid stopped (forced=$clientForced exitCode=$clientExitCode) at $([math]::Round($sw.Elapsed.TotalSeconds, 2))s"

    $serverDeadline = $DurationSeconds + 20
    while (-not $rustChild.HasExited -and $sw.Elapsed.TotalSeconds -lt $serverDeadline) {
        Start-Sleep -Milliseconds 500
    }
    if (-not $rustChild.HasExited) {
        throw "dayz-server missed its cooperative shutdown deadline (${serverDeadline}s)"
    }
    $rustExitCode = $rustChild.ExitCode

    # Parse rust-stdout.txt dedicated_stopped JSON record.
    $finalStdoutLines = @(Read-SharedLines -Path $rustStdout)
    $stoppedRec = $null
    foreach ($line in $finalStdoutLines) {
        $trimmed = $line.Trim()
        if (-not $trimmed.StartsWith('{')) { continue }
        try {
            $parsedLine = $trimmed | ConvertFrom-Json
            if ($null -ne $parsedLine -and $parsedLine.mode -eq 'dedicated_stopped') {
                $stoppedRec = $parsedLine
            }
        } catch { }
    }
    if ($null -ne $stoppedRec) {
        $dedicatedStoppedSummary = [pscustomobject]@{
            verify_signatures = Get-OptionalPropValue -Obj $stoppedRec -Name 'verify_signatures'
            pbo_verifications_passed = Get-OptionalPropValue -Obj $stoppedRec -Name 'pbo_verifications_passed'
            ticks = Get-OptionalPropValue -Obj $stoppedRec -Name 'ticks'
            p99_tick_us = Get-OptionalPropValue -Obj $stoppedRec -Name 'p99_tick_us'
            max_tick_us = Get-OptionalPropValue -Obj $stoppedRec -Name 'max_tick_us'
            packets_drained = Get-OptionalPropValue -Obj $stoppedRec -Name 'packets_drained'
            max_client_state_reached = Get-OptionalPropValue -Obj $stoppedRec -Name 'max_client_state_reached'
            inputs_received = Get-OptionalPropValue -Obj $stoppedRec -Name 'inputs_received'
            batches_coalesced = Get-OptionalPropValue -Obj $stoppedRec -Name 'batches_coalesced'
            players_spawned = Get-OptionalPropValue -Obj $stoppedRec -Name 'players_spawned'
            remote_players_replicated = Get-OptionalPropValue -Obj $stoppedRec -Name 'remote_players_replicated'
            creatures_spawned = Get-OptionalPropValue -Obj $stoppedRec -Name 'creatures_spawned'
            creatures_replicated = Get-OptionalPropValue -Obj $stoppedRec -Name 'creatures_replicated'
            ai_ticks = Get-OptionalPropValue -Obj $stoppedRec -Name 'ai_ticks'
            combat_events = Get-OptionalPropValue -Obj $stoppedRec -Name 'combat_events'
            combat_hits_validated = Get-OptionalPropValue -Obj $stoppedRec -Name 'combat_hits_validated'
            kills_recorded = Get-OptionalPropValue -Obj $stoppedRec -Name 'kills_recorded'
            respawns_completed = Get-OptionalPropValue -Obj $stoppedRec -Name 'respawns_completed'
            world_objects_persisted = Get-OptionalPropValue -Obj $stoppedRec -Name 'world_objects_persisted'
        }
    }

    # Inspect client logs (error_*.log, DayZ_x64_*.RPT, script_*.log, crash_*.log).
    $rptLogs = @(Get-ChildItem -LiteralPath $clientProfiles -Filter 'DayZ_x64_*.RPT' -File -ErrorAction SilentlyContinue)
    $errorLogs = @(Get-ChildItem -LiteralPath $clientProfiles -Filter 'error_*.log' -File -ErrorAction SilentlyContinue)
    $scriptLogs = @(Get-ChildItem -LiteralPath $clientProfiles -Filter 'script_*.log' -File -ErrorAction SilentlyContinue)
    $crashLogs = @(Get-ChildItem -LiteralPath $clientProfiles -Filter 'crash_*.log' -File -ErrorAction SilentlyContinue)

    $rptPaths = @($rptLogs | ForEach-Object { $_.FullName })
    $scriptPaths = @($scriptLogs | ForEach-Object { $_.FullName })
    $inspectPaths = @($errorLogs + $rptLogs + $scriptLogs | ForEach-Object { $_.FullName })
    $entityCreatedMatches = @()
    $scriptSyncEventsMatches = @()
    $aabbOverflowMatches = @()
    if ($rptPaths.Count -gt 0) {
        $entityCreatedMatches = @(Select-String -LiteralPath $rptPaths -Pattern "Create entity type 'SurvivorM_Mirek'" -SimpleMatch -ErrorAction SilentlyContinue | ForEach-Object { "$($_.Filename):$($_.LineNumber): $($_.Line.Trim())" })
    }
    if ($scriptPaths.Count -gt 0) {
        $scriptSyncEventsMatches = @(Select-String -LiteralPath $scriptPaths -Pattern 'SyncEvents -> RegisterEvents' -SimpleMatch -ErrorAction SilentlyContinue | ForEach-Object { "$($_.Filename):$($_.LineNumber): $($_.Line.Trim())" })
    }
    if ($inspectPaths.Count -gt 0) {
        $aabbOverflowMatches = @(Select-String -LiteralPath $inspectPaths -Pattern 'Overflow in AABB' -SimpleMatch -ErrorAction SilentlyContinue | ForEach-Object { "$($_.Filename):$($_.LineNumber): $($_.Line.Trim())" })
    }

    $clientLogSummary = [pscustomobject]@{
        rptLogs = @($rptLogs | ForEach-Object { $_.Name })
        errorLogs = @($errorLogs | ForEach-Object { $_.Name })
        scriptLogs = @($scriptLogs | ForEach-Object { $_.Name })
        crashLogs = @($crashLogs | ForEach-Object { $_.Name })
        entityCreatedCount = $entityCreatedMatches.Count
        entityCreatedLines = @($entityCreatedMatches | Select-Object -First 10)
        scriptSyncEventsCount = $scriptSyncEventsMatches.Count
        scriptSyncEventsLines = @($scriptSyncEventsMatches | Select-Object -First 10)
        aabbOverflowCount = $aabbOverflowMatches.Count
        aabbOverflowLines = @($aabbOverflowMatches | Select-Object -First 20)
    }

    $persistenceFiles = @(
        Get-ChildItem -LiteralPath $persistenceDir -Recurse -File -ErrorAction SilentlyContinue |
        Where-Object { $_.Length -gt 0 } |
        ForEach-Object {
            [pscustomobject]@{
                path = $_.FullName.Substring($persistenceDir.Length).TrimStart('\','/')
                bytes = $_.Length
                sha256 = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLower()
            }
        }
    )
    if (Test-Path -LiteralPath $playersBinPath -PathType Leaf) {
        $playersBinBytes = (Get-Item -LiteralPath $playersBinPath).Length
    }
    if (Test-Path -LiteralPath $worldObjectsBinPath -PathType Leaf) {
        $worldObjectsBinBytes = (Get-Item -LiteralPath $worldObjectsBinPath).Length
    }

    if ($rustExitCode -ne 0) {
        throw "dayz-server exited with non-zero code $rustExitCode"
    }
    if ($null -eq $dedicatedStoppedSummary) {
        throw "Missing 'dedicated_stopped' JSON record in $rustStdout"
    }
    if ($null -eq $dedicatedStoppedSummary.verify_signatures -or [int]$dedicatedStoppedSummary.verify_signatures -ne 2) {
        throw "Expected dedicated_stopped.verify_signatures == 2, got '$($dedicatedStoppedSummary.verify_signatures)'"
    }
    if ($null -eq $dedicatedStoppedSummary.pbo_verifications_passed -or [int]$dedicatedStoppedSummary.pbo_verifications_passed -lt 1) {
        throw "Expected dedicated_stopped.pbo_verifications_passed >= 1, got '$($dedicatedStoppedSummary.pbo_verifications_passed)'"
    }
    if ($null -eq $dedicatedStoppedSummary.max_client_state_reached -or [int]$dedicatedStoppedSummary.max_client_state_reached -lt 9) {
        throw "Expected dedicated_stopped.max_client_state_reached >= 9, got '$($dedicatedStoppedSummary.max_client_state_reached)'"
    }
    if ($null -eq $dedicatedStoppedSummary.players_spawned -or [int]$dedicatedStoppedSummary.players_spawned -lt 1) {
        throw "Expected dedicated_stopped.players_spawned >= 1, got '$($dedicatedStoppedSummary.players_spawned)'"
    }
    if ($null -eq $dedicatedStoppedSummary.remote_players_replicated -or [int]$dedicatedStoppedSummary.remote_players_replicated -lt 1) {
        throw "Expected dedicated_stopped.remote_players_replicated >= 1, got '$($dedicatedStoppedSummary.remote_players_replicated)'"
    }
    if ($null -eq $dedicatedStoppedSummary.creatures_spawned -or [int]$dedicatedStoppedSummary.creatures_spawned -lt 1) {
        throw "Expected dedicated_stopped.creatures_spawned >= 1, got '$($dedicatedStoppedSummary.creatures_spawned)'"
    }
    if ($null -eq $dedicatedStoppedSummary.creatures_replicated -or [int]$dedicatedStoppedSummary.creatures_replicated -lt 1) {
        throw "Expected dedicated_stopped.creatures_replicated >= 1, got '$($dedicatedStoppedSummary.creatures_replicated)'"
    }
    if ($null -eq $dedicatedStoppedSummary.combat_events -or [int]$dedicatedStoppedSummary.combat_events -lt 1) {
        throw "Expected dedicated_stopped.combat_events >= 1, got '$($dedicatedStoppedSummary.combat_events)'"
    }
    if ($null -eq $dedicatedStoppedSummary.combat_hits_validated -or [int]$dedicatedStoppedSummary.combat_hits_validated -lt 1) {
        throw "Expected dedicated_stopped.combat_hits_validated >= 1, got '$($dedicatedStoppedSummary.combat_hits_validated)'"
    }
    if ($null -eq $dedicatedStoppedSummary.kills_recorded -or [int]$dedicatedStoppedSummary.kills_recorded -lt 1) {
        throw "Expected dedicated_stopped.kills_recorded >= 1, got '$($dedicatedStoppedSummary.kills_recorded)'"
    }
    if ($null -eq $dedicatedStoppedSummary.respawns_completed -or [int]$dedicatedStoppedSummary.respawns_completed -lt 1) {
        throw "Expected dedicated_stopped.respawns_completed >= 1, got '$($dedicatedStoppedSummary.respawns_completed)'"
    }
    if ($crashLogs.Count -gt 0) {
        throw "Client crash log(s) detected: $($clientLogSummary.crashLogs -join ', ')"
    }
    if ($entityCreatedMatches.Count -eq 0) {
        throw "Missing `"Create entity type 'SurvivorM_Mirek'`" in client DayZ_x64_*.RPT"
    }
    if ($scriptSyncEventsMatches.Count -eq 0) {
        throw 'Missing "SyncEvents -> RegisterEvents" in client script_*.log'
    }
    if ($aabbOverflowMatches.Count -gt 0) {
        throw "Detected $($aabbOverflowMatches.Count) 'Overflow in AABB' warning(s) in client logs"
    }
    if ($playersBinBytes -le 0) {
        throw "Missing or empty persistence file: $playersBinPath"
    }
    if ($worldObjectsBinBytes -le 0) {
        throw "Missing or empty persistence file: $worldObjectsBinPath"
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
    $remUdp = @(Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -in $Port,$QueryPort } | ForEach-Object { "$($_.LocalAddress):$($_.LocalPort):$($_.OwningProcess)" })

    $doc = [pscustomobject]@{
        stage = 'stage11-combat-164423-loopback'
        syntheticPeers = $SyntheticPeers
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
        configPath = $cfgPath
        configSha256 = $cfgHash
        queryProbe = $probeSummary
        dedicatedStopped = $dedicatedStoppedSummary
        clientLogs = $clientLogSummary
        persistenceDir = $persistenceDir
        playersBinBytes = $playersBinBytes
        worldObjectsBinBytes = $worldObjectsBinBytes
        persistenceFiles = $persistenceFiles
        remainingProcesses = $remProcs
        remainingUdp29402Or29416 = $remUdp
        elapsedSeconds = [math]::Round($sw.Elapsed.TotalSeconds, 2)
        failure = $failure
    }
    $jsonOut = ($doc | ConvertTo-Json -Depth 7) + "`n"
    [IO.File]::WriteAllText($summaryPath, $jsonOut, [Text.UTF8Encoding]::new($false))
    [IO.File]::WriteAllText($receiptPath, $jsonOut, [Text.UTF8Encoding]::new($false))
    Write-Output ($doc | ConvertTo-Json -Compress -Depth 7)
}

$summaryOk = (Test-Path -LiteralPath $summaryPath -PathType Leaf) -and ((Get-Item -LiteralPath $summaryPath).Length -gt 0)
$sigVerOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.verify_signatures -and [int]$dedicatedStoppedSummary.verify_signatures -eq 2)
$pboPassOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.pbo_verifications_passed -and [int]$dedicatedStoppedSummary.pbo_verifications_passed -ge 1)
$maxStateOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.max_client_state_reached -and [int]$dedicatedStoppedSummary.max_client_state_reached -ge 9)
$spawnedOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.players_spawned -and [int]$dedicatedStoppedSummary.players_spawned -ge 1)
$remoteOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.remote_players_replicated -and [int]$dedicatedStoppedSummary.remote_players_replicated -ge 1)
$creaturesSpawnedOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.creatures_spawned -and [int]$dedicatedStoppedSummary.creatures_spawned -ge 1)
$creaturesRepOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.creatures_replicated -and [int]$dedicatedStoppedSummary.creatures_replicated -ge 1)
$combatEvtOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.combat_events -and [int]$dedicatedStoppedSummary.combat_events -ge 1)
$combatHitsOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.combat_hits_validated -and [int]$dedicatedStoppedSummary.combat_hits_validated -ge 1)
$killsOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.kills_recorded -and [int]$dedicatedStoppedSummary.kills_recorded -ge 1)
$respawnsOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.respawns_completed -and [int]$dedicatedStoppedSummary.respawns_completed -ge 1)

if (-not $summaryOk -or $failure -or $rustExitCode -ne 0 -or -not $sigVerOk -or -not $pboPassOk -or -not $maxStateOk -or -not $spawnedOk -or -not $remoteOk -or -not $creaturesSpawnedOk -or -not $creaturesRepOk -or -not $combatEvtOk -or -not $combatHitsOk -or -not $killsOk -or -not $respawnsOk -or $null -eq $clientLogSummary -or $clientLogSummary.crashLogs.Count -gt 0 -or $clientLogSummary.entityCreatedCount -eq 0 -or $clientLogSummary.scriptSyncEventsCount -eq 0 -or $clientLogSummary.aabbOverflowCount -gt 0 -or $playersBinBytes -le 0 -or $worldObjectsBinBytes -le 0 -or $remProcs.Count -gt 0 -or $remUdp.Count -gt 0) {
    exit 1
}
