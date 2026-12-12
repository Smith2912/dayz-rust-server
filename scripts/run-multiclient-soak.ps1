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
$cargoToml = Join-Path $RepoRoot 'Cargo.toml'

$evDir = [IO.Path]::GetFullPath($EvidenceDir)
$clientProfiles = Join-Path $evDir 'client-profiles'
$persistenceDir = Join-Path $evDir 'storage_1'
$playersBinPath = Join-Path $persistenceDir 'players.bin'
$cfgPath = Join-Path $evDir 'serverDZ.cfg'
$cargoLog = Join-Path $evDir 'cargo-multiclient-soak.log'
$rustStdout = Join-Path $evDir 'rust-stdout.txt'
$rustStderr = Join-Path $evDir 'rust-stderr.txt'
$readyProbe = Join-Path $evDir 'rust-ready-probe.json'
$receipt = Join-Path $evDir 'run-receipt.json'
$appIdFile = Join-Path $evDir 'steam_appid.txt'

# Strict pre-flight checks before creating directories or launching processes.
if (Test-Path -LiteralPath $evDir) {
    throw "Evidence directory already exists: $evDir"
}
foreach ($reqPath in @($cargoToml, $rustExe, $probeExe, $clientExe, $ServerRoot)) {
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
hostname = "Rust DayZ Multi-Client Soak (Loopback)";
password = "";
passwordAdmin = "";
description = "Wave 6 multi-client soak plus retail loopback";
enableWhitelist = 0;
maxPlayers = 8;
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
$persistenceFiles = @()
$playersBinBytes = 0
$clientLogSummary = $null
$cargoSoak = [pscustomobject]@{
    command = 'cargo test --release --offline --locked -p dayz-bootstrap --bin dayz-server multiclient'
    exitCode = $null
    passed = $false
    logPath = $cargoLog
}
$failure = $null
$sw = [Diagnostics.Stopwatch]::StartNew()

try {
    # Phase 1: Release offline multi-client soak tests (doors, inventory, chat, movement, logout->rejoin persistence).
    $cInfo = [Diagnostics.ProcessStartInfo]::new('cargo', 'test --release --offline --locked -p dayz-bootstrap --bin dayz-server multiclient')
    $cInfo.WorkingDirectory = $RepoRoot
    $cInfo.UseShellExecute = $false
    $cInfo.RedirectStandardOutput = $true
    $cInfo.RedirectStandardError = $true
    $cProc = [Diagnostics.Process]::Start($cInfo)
    $cOut = $cProc.StandardOutput.ReadToEnd()
    $cErr = $cProc.StandardError.ReadToEnd()
    $cProc.WaitForExit()
    $cargoExit = $cProc.ExitCode
    $cProc.Dispose()

    [IO.File]::WriteAllText($cargoLog, $cOut + "`n--- STDERR ---`n" + $cErr, [Text.UTF8Encoding]::new($false))
    $cargoSoak.exitCode = $cargoExit
    $cargoSoak.passed = ($cargoExit -eq 0)
    if ($cargoExit -ne 0) {
        throw "cargo multiclient soak test failed with exit code $cargoExit (see $cargoLog)"
    }
    Write-Output "Cargo release multiclient soak tests passed at $([math]::Round($sw.Elapsed.TotalSeconds, 2))s"

    # Phase 2: Live retail DayZ_x64.exe loopback against release dayz-server.exe run.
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

    $readyStartSec = $sw.Elapsed.TotalSeconds
    while (-not $rustChild.HasExited -and ($sw.Elapsed.TotalSeconds - $readyStartSec) -lt 45) {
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
                        Write-Output "Release server ready & A2S_INFO verified at $([math]::Round($sw.Elapsed.TotalSeconds, 2))s"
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

    $serverStartSec = $readyStartSec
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
    while (-not $rustChild.HasExited -and ($sw.Elapsed.TotalSeconds - $clientLaunchElapsed) -lt 80 -and ($sw.Elapsed.TotalSeconds - $serverStartSec) -lt $clientHardCap) {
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
    while (-not $rustChild.HasExited -and ($sw.Elapsed.TotalSeconds - $serverStartSec) -lt $serverDeadline) {
        Start-Sleep -Milliseconds 500
    }
    if (-not $rustChild.HasExited) {
        throw "dayz-server missed its cooperative shutdown deadline (${serverDeadline}s)"
    }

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
        stage = 'multiclient-soak-164423-loopback'
        cargoSoak = $cargoSoak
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
        clientLogs = $clientLogSummary
        persistenceDir = $persistenceDir
        playersBinBytes = $playersBinBytes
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
if (-not $receiptOk -or $failure -or -not $cargoSoak.passed -or $rustExitCode -ne 0 -or $null -eq $clientLogSummary -or $clientLogSummary.crashLogs.Count -gt 0 -or $clientLogSummary.entityCreatedCount -eq 0 -or $clientLogSummary.scriptSyncEventsCount -eq 0 -or $clientLogSummary.aabbOverflowCount -gt 0 -or $playersBinBytes -le 0 -or $remProcs.Count -gt 0 -or $remUdp.Count -gt 0) {
    exit 1
}
