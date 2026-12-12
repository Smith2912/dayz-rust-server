param(
    [string]$EvidenceDir = (Join-Path (Resolve-Path (Join-Path $PSScriptRoot '..')).Path 'local\evidence\'),
    [string]$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path,
    [string]$ServerRoot = 'C:\Program Files (x86)\Steam\steamapps\common\DayZServer',
    [string]$ClientDir = 'C:\Program Files (x86)\Steam\steamapps\common\DayZ',
    [string]$BindIp = '127.0.0.1',
    [int]$Port = 29402,
    [int]$QueryPort = 29416,
    [int]$DurationSeconds = 110
)

$ErrorActionPreference = 'Stop'

$clientExe = Join-Path $ClientDir 'DayZ_x64.exe'
$rustExe = Join-Path $RepoRoot 'target\release\dayz-server.exe'
$probeExe = Join-Path $RepoRoot 'target\release\dayz-query-probe.exe'
if (-not (Test-Path -LiteralPath $probeExe -PathType Leaf)) {
    $probeExe = Join-Path $RepoRoot 'target\debug\dayz-query-probe.exe'
}

$evDir = [IO.Path]::GetFullPath($EvidenceDir)
$clientProfiles = Join-Path $evDir 'client-profiles'
$persistenceDir = Join-Path $evDir 'storage_1'
$playersBinPath = Join-Path $persistenceDir 'players.bin'
$worldObjectsBinPath = Join-Path $persistenceDir 'world_objects.bin'
$cfgPath = Join-Path $evDir 'serverDZ.cfg'
$rustStdout = Join-Path $evDir 'rust-stdout.txt'
$rustStderr = Join-Path $evDir 'rust-stderr.txt'
$readyProbe = Join-Path $evDir 'rust-ready-probe.json'
$receipt = Join-Path $evDir 'run-receipt.json'
$appIdFile = Join-Path $evDir 'steam_appid.txt'

# Strict pre-flight checks before creating directories or launching processes.
if (Test-Path -LiteralPath $evDir) {
    throw "Evidence directory already exists: $evDir"
}
foreach ($reqPath in @($rustExe, $probeExe, $clientExe, $ServerRoot)) {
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
New-Item -Path $persistenceDir -ItemType Directory -Force | Out-Null
[IO.File]::WriteAllText($appIdFile, "221100`n", [Text.UTF8Encoding]::new($false))

$serverCfgText = @"
hostname = "Rust DayZ Stage 8 Survival AI (Loopback)";
password = "";
passwordAdmin = "";
description = "Stage 8 survival, creature AI, combat, and world persistence loopback";
enableWhitelist = 0;
maxPlayers = 4;
verifySignatures = 0;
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
        ('--persistence-dir="{0}"' -f $persistenceDir)
        '--verify-signatures=0'
        ('--duration-seconds={0}' -f $DurationSeconds)
        '--steam-auth'
        ('--server-root="{0}"' -f $ServerRoot)
    ) -join ' '

    $rustChild = Start-Process -FilePath $rustExe -ArgumentList $rustArgs -WorkingDirectory $evDir -WindowStyle Hidden -PassThru `
        -RedirectStandardOutput $rustStdout `
        -RedirectStandardError $rustStderr
    $null = $rustChild.Handle
    $rustPid = $rustChild.Id
    $rustStartedUtc = $rustChild.StartTime.ToUniversalTime().ToString('o')
    Write-Output "Started release dayz-server (run --duration-seconds=$DurationSeconds --steam-auth) PID=$rustPid"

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
            ticks = Get-OptionalPropValue -Obj $stoppedRec -Name 'ticks'
            p99_tick_us = Get-OptionalPropValue -Obj $stoppedRec -Name 'p99_tick_us'
            max_tick_us = Get-OptionalPropValue -Obj $stoppedRec -Name 'max_tick_us'
            packets_drained = Get-OptionalPropValue -Obj $stoppedRec -Name 'packets_drained'
            max_client_state_reached = Get-OptionalPropValue -Obj $stoppedRec -Name 'max_client_state_reached'
            inputs_received = Get-OptionalPropValue -Obj $stoppedRec -Name 'inputs_received'
            batches_coalesced = Get-OptionalPropValue -Obj $stoppedRec -Name 'batches_coalesced'
            players_spawned = Get-OptionalPropValue -Obj $stoppedRec -Name 'players_spawned'
            creatures_spawned = Get-OptionalPropValue -Obj $stoppedRec -Name 'creatures_spawned'
            ai_ticks = Get-OptionalPropValue -Obj $stoppedRec -Name 'ai_ticks'
            world_objects_persisted = Get-OptionalPropValue -Obj $stoppedRec -Name 'world_objects_persisted'
            combat_events = Get-OptionalPropValue -Obj $stoppedRec -Name 'combat_events'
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
    if ($null -eq $dedicatedStoppedSummary.max_client_state_reached -or [int]$dedicatedStoppedSummary.max_client_state_reached -lt 9) {
        throw "Expected dedicated_stopped.max_client_state_reached >= 9, got '$($dedicatedStoppedSummary.max_client_state_reached)'"
    }
    if ($null -eq $dedicatedStoppedSummary.creatures_spawned -or [int]$dedicatedStoppedSummary.creatures_spawned -le 0) {
        throw "Expected dedicated_stopped.creatures_spawned > 0, got '$($dedicatedStoppedSummary.creatures_spawned)'"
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
        stage = 'stage8-survival-ai-164423-loopback'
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
    [IO.File]::WriteAllText($receipt, ($doc | ConvertTo-Json -Depth 6) + "`n", [Text.UTF8Encoding]::new($false))
    Write-Output ($doc | ConvertTo-Json -Compress -Depth 6)
}

$receiptOk = (Test-Path -LiteralPath $receipt -PathType Leaf) -and ((Get-Item -LiteralPath $receipt).Length -gt 0)
$maxStateOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.max_client_state_reached -and [int]$dedicatedStoppedSummary.max_client_state_reached -ge 9)
$creaturesOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.creatures_spawned -and [int]$dedicatedStoppedSummary.creatures_spawned -gt 0)
if (-not $receiptOk -or $failure -or $rustExitCode -ne 0 -or -not $maxStateOk -or -not $creaturesOk -or $null -eq $clientLogSummary -or $clientLogSummary.crashLogs.Count -gt 0 -or $clientLogSummary.entityCreatedCount -eq 0 -or $clientLogSummary.scriptSyncEventsCount -eq 0 -or $clientLogSummary.aabbOverflowCount -gt 0 -or $playersBinBytes -le 0 -or $worldObjectsBinBytes -le 0 -or $remProcs.Count -gt 0 -or $remUdp.Count -gt 0) {
    exit 1
}
