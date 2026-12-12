param(
    [string]$EvidenceDir = (Join-Path (Resolve-Path (Join-Path $PSScriptRoot '..')).Path ("local\evidence\dayz-stage12-modded-{0}" -f (Get-Date -Format 'yyyyMMdd-HHmmss'))),
    [string]$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path,
    [string]$ServerRoot = 'C:\Program Files (x86)\Steam\steamapps\common\DayZServer',
    [string]$ClientDir = 'C:\Program Files (x86)\Steam\steamapps\common\DayZ',
    [string]$BindIp = '127.0.0.1',
    [int]$Port = 29402,
    [int]$QueryPort = 29416,
    [string]$ServerMods = '@CF;@VPPAdminTools',
    [string]$VppSuperAdmins = '',
    [int]$SyntheticPeers = 1,
    [int]$DurationSeconds = 110,
    [switch]$SkipPersistenceRoundtrip
)

$ErrorActionPreference = 'Stop'

$clientExe = Join-Path $ClientDir 'DayZ_x64.exe'
$rustExe = Join-Path $RepoRoot 'target\release\dayz-server.exe'
if (-not (Test-Path -LiteralPath $rustExe -PathType Leaf)) {
    $gnuRustExe = Join-Path $RepoRoot 'target\x86_64-pc-windows-gnu\release\dayz-server.exe'
    if (Test-Path -LiteralPath $gnuRustExe -PathType Leaf) {
        $rustExe = $gnuRustExe
    } else {
        $debugRustExe = Join-Path $RepoRoot 'target\debug\dayz-server.exe'
        if (Test-Path -LiteralPath $debugRustExe -PathType Leaf) {
            $rustExe = $debugRustExe
        }
    }
}
$probeExe = Join-Path $RepoRoot 'target\release\dayz-query-probe.exe'
if (-not (Test-Path -LiteralPath $probeExe -PathType Leaf)) {
    $gnuProbeExe = Join-Path $RepoRoot 'target\x86_64-pc-windows-gnu\release\dayz-query-probe.exe'
    if (Test-Path -LiteralPath $gnuProbeExe -PathType Leaf) {
        $probeExe = $gnuProbeExe
    } else {
        $probeExe = Join-Path $RepoRoot 'target\debug\dayz-query-probe.exe'
    }
}
$keysDir = Join-Path $ServerRoot 'keys'

function Resolve-ModDirectory {
    param(
        [string]$BaseDir,
        [string]$ModToken,
        [bool]$PreferWorkshop = $false
    )
    $trimmed = $ModToken.Trim()
    if ([string]::IsNullOrWhiteSpace($trimmed)) { return $null }
    if ([IO.Path]::IsPathRooted($trimmed)) {
        if (Test-Path -LiteralPath $trimmed -PathType Container) { return $trimmed }
        return $null
    }
    $workshopPath = Join-Path (Join-Path $BaseDir '!Workshop') $trimmed
    $directPath = Join-Path $BaseDir $trimmed
    $candidates = if ($PreferWorkshop) { @($workshopPath, $directPath) } else { @($directPath, $workshopPath) }
    foreach ($cand in $candidates) {
        if (Test-Path -LiteralPath $cand -PathType Container) {
            return $cand
        }
    }
    return $null
}

function Get-ModPboInventory {
    param([string]$ModDir)
    $map = @{}
    foreach ($sub in @('addons', 'dta')) {
        $subDir = Join-Path $ModDir $sub
        if (-not (Test-Path -LiteralPath $subDir -PathType Container)) { continue }
        $pbos = @(Get-ChildItem -LiteralPath $subDir -Filter '*.pbo' -File -ErrorAction SilentlyContinue | Sort-Object Name)
        foreach ($pbo in $pbos) {
            $relKey = ("{0}/{1}" -f $sub, $pbo.Name).ToLowerInvariant()
            $bisigns = @(Get-ChildItem -LiteralPath $subDir -Filter ("{0}.*.bisign" -f $pbo.Name) -File -ErrorAction SilentlyContinue | Sort-Object Name)
            $keySuffixes = @()
            foreach ($bs in $bisigns) {
                $prefixLen = ($pbo.Name + '.').Length
                $suffixLen = '.bisign'.Length
                if ($bs.Name.Length -gt ($prefixLen + $suffixLen)) {
                    $keySuffixes += $bs.Name.Substring($prefixLen, $bs.Name.Length - $prefixLen - $suffixLen).ToLowerInvariant()
                }
            }
            $map[$relKey] = [pscustomobject]@{
                relKey = $relKey
                name = $pbo.Name
                fullPath = $pbo.FullName
                bytes = $pbo.Length
                sha256 = (Get-FileHash -LiteralPath $pbo.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
                bisignFiles = @($bisigns | ForEach-Object { $_.Name })
                bisignKeys = @($keySuffixes | Sort-Object -Unique)
                bisignSha256s = @($bisigns | ForEach-Object { (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant() })
            }
        }
    }
    return $map
}

function Get-BikeyNamesInDir {
    param([string]$Dir)
    if (-not (Test-Path -LiteralPath $Dir -PathType Container)) { return @() }
    return @(
        Get-ChildItem -LiteralPath $Dir -Filter '*.bikey' -File -ErrorAction SilentlyContinue |
        ForEach-Object { [IO.Path]::GetFileNameWithoutExtension($_.Name).ToLowerInvariant() } |
        Sort-Object -Unique
    )
}

function Test-IsReparseLink {
    param([string]$Path)
    try {
        $item = Get-Item -LiteralPath $Path -Force -ErrorAction Stop
        return (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)
    } catch {
        return $false
    }
}

$modTokens = @($ServerMods -split ';' | ForEach-Object { $_.Trim() } | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
if ($modTokens.Count -lt 2) {
    throw "Expected at least 2 mods in -ServerMods (e.g. '@CF;@VPPAdminTools'), got '$ServerMods'"
}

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

# Pre-flight matched client/server PBO + .bisign + .bikey parity verification.
$serverBikeyNames = @(Get-BikeyNamesInDir -Dir $keysDir)
$clientModDirs = @()
$pboParityMods = @()
$totalMatchedPbos = 0
$allVerifiedBikeyNames = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)

foreach ($modToken in $modTokens) {
    $srvModDir = Resolve-ModDirectory -BaseDir $ServerRoot -ModToken $modToken -PreferWorkshop $false
    if ($null -eq $srvModDir) {
        throw "Required server mod directory missing for '$modToken' under '$ServerRoot'"
    }
    $cliModDir = Resolve-ModDirectory -BaseDir $ClientDir -ModToken $modToken -PreferWorkshop $true
    if ($null -eq $cliModDir) {
        throw "Required client mod directory missing for '$modToken' under '$ClientDir' or '$ClientDir\!Workshop'"
    }
    $clientModDirs += $cliModDir

    $srvInv = Get-ModPboInventory -ModDir $srvModDir
    $cliInv = Get-ModPboInventory -ModDir $cliModDir
    if ($srvInv.Count -eq 0) {
        throw "Server mod '$modToken' ($srvModDir) contains no PBO archives under addons/ or dta/"
    }
    if ($cliInv.Count -eq 0) {
        throw "Client mod '$modToken' ($cliModDir) contains no PBO archives under addons/ or dta/"
    }

    $modBikeyNames = @(($serverBikeyNames + (Get-BikeyNamesInDir -Dir (Join-Path $srvModDir 'keys'))) | Sort-Object -Unique)
    $srvKeys = @($srvInv.Keys | Sort-Object)
    $cliKeys = @($cliInv.Keys | Sort-Object)
    $missingOnClient = @($srvKeys | Where-Object { -not $cliInv.ContainsKey($_) })
    $extraOnClient = @($cliKeys | Where-Object { -not $srvInv.ContainsKey($_) })
    if ($missingOnClient.Count -gt 0 -or $extraOnClient.Count -gt 0) {
        throw "Client/server PBO list mismatch for '$modToken': missingOnClient=[$($missingOnClient -join ', ')] extraOnClient=[$($extraOnClient -join ', ')]"
    }

    $modMatchedPbos = @()
    foreach ($relKey in $srvKeys) {
        $sEntry = $srvInv[$relKey]
        $cEntry = $cliInv[$relKey]
        if ($sEntry.sha256 -ne $cEntry.sha256) {
            throw "Client/server PBO SHA-256 mismatch for '$modToken' ($relKey): server=$($sEntry.sha256) client=$($cEntry.sha256)"
        }
        if ($sEntry.bisignFiles.Count -eq 0) {
            throw "Server mod PBO '$modToken/$relKey' is missing required .bisign for verifySignatures=2"
        }
        if ($cEntry.bisignFiles.Count -eq 0) {
            throw "Client mod PBO '$modToken/$relKey' is missing required .bisign for verifySignatures=2"
        }
        $sharedBisignKeys = @($sEntry.bisignKeys | Where-Object { $cEntry.bisignKeys -contains $_ })
        if ($sharedBisignKeys.Count -eq 0) {
            throw "Client/server .bisign key mismatch for '$modToken/$relKey': server=[$($sEntry.bisignKeys -join ', ')] client=[$($cEntry.bisignKeys -join ', ')]"
        }
        $trustedSharedKeys = @($sharedBisignKeys | Where-Object { $modBikeyNames -contains $_ })
        if ($trustedSharedKeys.Count -eq 0) {
            throw "No trusted .bikey found in '$keysDir' or '$srvModDir\keys' for '$modToken/$relKey' (bisign keys: $($sharedBisignKeys -join ', '))"
        }
        foreach ($tk in $trustedSharedKeys) { $null = $allVerifiedBikeyNames.Add($tk) }
        $totalMatchedPbos += 1
        $modMatchedPbos += [pscustomobject]@{
            relPath = $relKey
            bytes = $sEntry.bytes
            sha256 = $sEntry.sha256
            trustedKeys = $trustedSharedKeys
        }
    }

    $pboParityMods += [pscustomobject]@{
        mod = $modToken
        serverDir = $srvModDir
        clientDir = $cliModDir
        serverIsSymlink = (Test-IsReparseLink -Path $srvModDir)
        clientIsSymlink = (Test-IsReparseLink -Path $cliModDir)
        matchedPboCount = $modMatchedPbos.Count
        pbos = $modMatchedPbos
    }
}

$clientModArg = ($clientModDirs -join ';')
$pboParitySummary = [pscustomobject]@{
    verified = $true
    modCount = $pboParityMods.Count
    totalMatchedPbos = $totalMatchedPbos
    verifiedBikeys = @($allVerifiedBikeyNames | Sort-Object)
    mods = $pboParityMods
}
Write-Output "Pre-flight matched client/server PBO parity verified: $($pboParitySummary.modCount) mods, $totalMatchedPbos matched PBOs, bikeys=[$($pboParitySummary.verifiedBikeys -join ', ')]"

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

# Provision VPPAdminTools SuperAdmins allowlist file (empty by default => fail-closed deny).
$vppSuperDir = Join-Path $serverProfiles 'VPPAdminTools\Permissions\SuperAdmins'
New-Item -Path $vppSuperDir -ItemType Directory -Force | Out-Null
$superAdminLines = @(
    $VppSuperAdmins -split '[,;]' |
    ForEach-Object { $_.Trim() } |
    Where-Object { $_ -match '^\d{17}$' }
)
$superAdminText = if ($superAdminLines.Count -gt 0) { ($superAdminLines -join "`n") + "`n" } else { '' }
[IO.File]::WriteAllText((Join-Path $vppSuperDir 'SuperAdmins.txt'), $superAdminText, [Text.UTF8Encoding]::new($false))

$serverCfgText = @"
hostname = "Rust DayZ Stage 12 Modded (Loopback)";
password = "";
passwordAdmin = "";
description = "Stage 12 modded @CF + @VPPAdminTools sigVer=2 and hybrid Enforce VM loopback";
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

$rustHash = (Get-FileHash -LiteralPath $rustExe -Algorithm SHA256).Hash.ToLowerInvariant()
$clientHash = (Get-FileHash -LiteralPath $clientExe -Algorithm SHA256).Hash.ToLowerInvariant()
$cfgHash = (Get-FileHash -LiteralPath $cfgPath -Algorithm SHA256).Hash.ToLowerInvariant()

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

function Invoke-DayzServerCli {
    param([string[]]$ArgList)
    $psi = [Diagnostics.ProcessStartInfo]::new($rustExe, ($ArgList -join ' '))
    $psi.WorkingDirectory = $evDir
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $proc = [Diagnostics.Process]::Start($psi)
    $stdoutText = $proc.StandardOutput.ReadToEnd()
    $stderrText = $proc.StandardError.ReadToEnd()
    $proc.WaitForExit()
    $code = $proc.ExitCode
    $proc.Dispose()
    return [pscustomobject]@{
        exitCode = $code
        stdout = $stdoutText
        stderr = $stderrText
    }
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
$persistenceRoundtripSummary = $null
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
        '-noFilePatching'
        '-dologs'
        '-adminlog'
        ('--mod="{0}"' -f $ServerMods)
        ('--synthetic-peers={0}' -f $SyntheticPeers)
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
    Write-Output "Started release dayz-server (run --verify-signatures=2 -noFilePatching --mod=$ServerMods --synthetic-peers=$SyntheticPeers --duration-seconds=$DurationSeconds --steam-auth) PID=$rustPid"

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
                        $extraObj = Get-OptionalPropValue -Obj $probeJson.result.info -Name 'extra'
                        $keywordsStr = [string](Get-OptionalPropValue -Obj $extraObj -Name 'keywords')
                        $probeSummary = [pscustomobject]@{
                            name = $probeJson.result.info.name
                            map = $probeJson.result.info.map
                            players = $probeJson.result.info.players
                            maxPlayers = $probeJson.result.info.max_players
                            version = $probeJson.result.info.version
                            keywords = $keywordsStr
                            hasModTag = ($keywordsStr -match '(^|,)mod(,|$)')
                            connectHint = $probeJson.result.connect_address_hint
                        }
                        $ready = $true
                        Write-Output "Release modded server ready & A2S_INFO verified at $([math]::Round($sw.Elapsed.TotalSeconds, 2))s (name='$($probeSummary.name)' modTag=$($probeSummary.hasModTag))"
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
    if (-not $probeSummary.hasModTag) {
        throw "A2S_INFO keywords missing expected 'mod' tag: '$($probeSummary.keywords)'"
    }

    $clientArgs = ('-connect={0}:{1}:{2} -port={1} -nosplash -nopause -window "-profiles={3}" "-mod={4}"' -f $BindIp, $Port, $QueryPort, $clientProfiles, $clientModArg)
    $clientChild = Start-Process -FilePath $clientExe -ArgumentList $clientArgs -WorkingDirectory $ClientDir -PassThru `
        -RedirectStandardOutput (Join-Path $evDir 'client-stdout.txt') `
        -RedirectStandardError (Join-Path $evDir 'client-stderr.txt')
    $null = $clientChild.Handle
    $clientPid = $clientChild.Id
    $clientStartedUtc = $clientChild.StartTime.ToUniversalTime().ToString('o')
    $clientLaunched = $true
    $clientLaunchElapsed = $sw.Elapsed.TotalSeconds
    Write-Output "Started modded DayZ_x64 client PID=$clientPid at $([math]::Round($clientLaunchElapsed, 2))s"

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
        $modsLoadedRaw = Get-OptionalPropValue -Obj $stoppedRec -Name 'mods_loaded'
        $modsLoadedArr = if ($null -eq $modsLoadedRaw) { @() } else { @($modsLoadedRaw | ForEach-Object { "$_" }) }
        $dedicatedStoppedSummary = [pscustomobject]@{
            verify_signatures = Get-OptionalPropValue -Obj $stoppedRec -Name 'verify_signatures'
            pbo_verifications_passed = Get-OptionalPropValue -Obj $stoppedRec -Name 'pbo_verifications_passed'
            pbo_verifications_rejected = Get-OptionalPropValue -Obj $stoppedRec -Name 'pbo_verifications_rejected'
            last_pbo_reject_code = Get-OptionalPropValue -Obj $stoppedRec -Name 'last_pbo_reject_code'
            last_pbo_reject_reason = Get-OptionalPropValue -Obj $stoppedRec -Name 'last_pbo_reject_reason'
            mods_loaded = $modsLoadedArr
            enforce_hooks_executed = Get-OptionalPropValue -Obj $stoppedRec -Name 'enforce_hooks_executed'
            mod_rpcs_handled = Get-OptionalPropValue -Obj $stoppedRec -Name 'mod_rpcs_handled'
            mod_rpcs_denied = Get-OptionalPropValue -Obj $stoppedRec -Name 'mod_rpcs_denied'
            economy_overrides_loaded = Get-OptionalPropValue -Obj $stoppedRec -Name 'economy_overrides_loaded'
            graceful_shutdown_reason = Get-OptionalPropValue -Obj $stoppedRec -Name 'graceful_shutdown_reason'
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
            world_objects_persisted = Get-OptionalPropValue -Obj $stoppedRec -Name 'world_objects_persisted'
            persistence_backups = Get-OptionalPropValue -Obj $stoppedRec -Name 'persistence_backups'
            anticheat_violations = Get-OptionalPropValue -Obj $stoppedRec -Name 'anticheat_violations'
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
    $modScriptMatches = @()
    $pboKickMatches = @()
    $aabbOverflowMatches = @()
    if ($rptPaths.Count -gt 0) {
        $entityCreatedMatches = @(Select-String -LiteralPath $rptPaths -Pattern "Create entity type 'SurvivorM_Mirek'" -SimpleMatch -ErrorAction SilentlyContinue | ForEach-Object { "$($_.Filename):$($_.LineNumber): $($_.Line.Trim())" })
    }
    if ($scriptPaths.Count -gt 0) {
        $scriptSyncEventsMatches = @(Select-String -LiteralPath $scriptPaths -Pattern 'SyncEvents -> RegisterEvents' -SimpleMatch -ErrorAction SilentlyContinue | ForEach-Object { "$($_.Filename):$($_.LineNumber): $($_.Line.Trim())" })
        $modScriptMatches = @(Select-String -LiteralPath $scriptPaths -Pattern 'VPPAdminTools|RPCManager|Community Framework' -ErrorAction SilentlyContinue | ForEach-Object { "$($_.Filename):$($_.LineNumber): $($_.Line.Trim())" })
    }
    if ($inspectPaths.Count -gt 0) {
        $aabbOverflowMatches = @(Select-String -LiteralPath $inspectPaths -Pattern 'Overflow in AABB' -SimpleMatch -ErrorAction SilentlyContinue | ForEach-Object { "$($_.Filename):$($_.LineNumber): $($_.Line.Trim())" })
        $pboKickMatches = @(Select-String -LiteralPath $inspectPaths -Pattern 'PBO verification failed|wrong signature|missing PBO|client kicked' -ErrorAction SilentlyContinue | ForEach-Object { "$($_.Filename):$($_.LineNumber): $($_.Line.Trim())" })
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
        modScriptEvidenceCount = $modScriptMatches.Count
        modScriptEvidenceLines = @($modScriptMatches | Select-Object -First 10)
        pboKickCount = $pboKickMatches.Count
        pboKickLines = @($pboKickMatches | Select-Object -First 10)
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
                sha256 = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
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
    if ($null -eq $dedicatedStoppedSummary.pbo_verifications_rejected -or [int]$dedicatedStoppedSummary.pbo_verifications_rejected -ne 0) {
        throw "Expected dedicated_stopped.pbo_verifications_rejected == 0, got '$($dedicatedStoppedSummary.pbo_verifications_rejected)' (last_reject=$($dedicatedStoppedSummary.last_pbo_reject_code): $($dedicatedStoppedSummary.last_pbo_reject_reason))"
    }
    $modsList = @($dedicatedStoppedSummary.mods_loaded)
    $hasCf = @($modsList | Where-Object { "$_" -match 'CF' }).Count -ge 1
    $hasVpp = @($modsList | Where-Object { "$_" -match 'VPPAdminTools' }).Count -ge 1
    if ($modsList.Count -lt 2 -or -not $hasCf -or -not $hasVpp) {
        throw "Expected mods_loaded to contain CF and VPPAdminTools (Count >= 2), got: $($modsList -join ', ')"
    }
    if ($null -eq $dedicatedStoppedSummary.enforce_hooks_executed -or [int]$dedicatedStoppedSummary.enforce_hooks_executed -lt 1) {
        throw "Expected dedicated_stopped.enforce_hooks_executed >= 1, got '$($dedicatedStoppedSummary.enforce_hooks_executed)'"
    }
    if ($null -eq $dedicatedStoppedSummary.mod_rpcs_handled -or [int]$dedicatedStoppedSummary.mod_rpcs_handled -lt 1) {
        throw "Expected dedicated_stopped.mod_rpcs_handled >= 1, got '$($dedicatedStoppedSummary.mod_rpcs_handled)'"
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
    if ($crashLogs.Count -gt 0) {
        throw "Client crash log(s) detected: $($clientLogSummary.crashLogs -join ', ')"
    }
    if ($pboKickMatches.Count -gt 0) {
        throw "Detected $($pboKickMatches.Count) client PBO/signature kick log line(s)"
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

    # Post-shutdown persistence round-trip verification (JSON + Vanilla SQLite/CE formats).
    if (-not $SkipPersistenceRoundtrip) {
        $jsonBundlePath = Join-Path $evDir 'persistence-export.json'
        $reimportJsonDir = Join-Path $evDir 'storage_reimport_json'
        $vanillaExportDir = Join-Path $evDir 'storage_vanilla'
        $reimportVanillaDir = Join-Path $evDir 'storage_reimport_vanilla'

        $expJson = Invoke-DayzServerCli -ArgList @('export-json', ('"{0}"' -f $persistenceDir), ('"{0}"' -f $jsonBundlePath))
        if ($expJson.exitCode -ne 0 -or -not (Test-Path -LiteralPath $jsonBundlePath -PathType Leaf)) {
            throw "Persistence export-json failed (exit=$($expJson.exitCode)): $($expJson.stderr)"
        }
        $impJson = Invoke-DayzServerCli -ArgList @('import-json', ('"{0}"' -f $jsonBundlePath), ('"{0}"' -f $reimportJsonDir))
        if ($impJson.exitCode -ne 0 -or -not (Test-Path -LiteralPath (Join-Path $reimportJsonDir 'players.bin') -PathType Leaf)) {
            throw "Persistence import-json failed (exit=$($impJson.exitCode)): $($impJson.stderr)"
        }

        $expVan = Invoke-DayzServerCli -ArgList @('export-vanilla', ('"{0}"' -f $persistenceDir), ('"{0}"' -f $vanillaExportDir))
        if ($expVan.exitCode -ne 0) {
            throw "Persistence export-vanilla failed (exit=$($expVan.exitCode)): $($expVan.stderr)"
        }
        $vanillaPlayersDb = Join-Path $vanillaExportDir 'players.db'
        $vanillaTypesBin = Join-Path $vanillaExportDir 'data\types.bin'
        if (-not (Test-Path -LiteralPath $vanillaPlayersDb -PathType Leaf)) {
            throw "Vanilla export missing players.db at $vanillaPlayersDb"
        }
        $dbHeaderBytes = [IO.File]::ReadAllBytes($vanillaPlayersDb)
        $sqliteMagic = if ($dbHeaderBytes.Length -ge 16) { [Text.Encoding]::ASCII.GetString($dbHeaderBytes, 0, 15) } else { '' }
        if ($dbHeaderBytes.Length -lt 16 -or $sqliteMagic -ne 'SQLite format 3' -or $dbHeaderBytes[15] -ne 0) {
            throw "Exported players.db header mismatch: expected 'SQLite format 3\0' (len >= 16), got len=$($dbHeaderBytes.Length) prefix='$sqliteMagic'"
        }
        $impVan = Invoke-DayzServerCli -ArgList @('import-vanilla', ('"{0}"' -f $vanillaExportDir), ('"{0}"' -f $reimportVanillaDir))
        if ($impVan.exitCode -ne 0 -or -not (Test-Path -LiteralPath (Join-Path $reimportVanillaDir 'players.bin') -PathType Leaf)) {
            throw "Persistence import-vanilla failed (exit=$($impVan.exitCode)): $($impVan.stderr)"
        }

        $persistenceRoundtripSummary = [pscustomobject]@{
            verified = $true
            jsonBundleBytes = (Get-Item -LiteralPath $jsonBundlePath).Length
            vanillaPlayersDbBytes = $dbHeaderBytes.Length
            vanillaTypesBinExists = (Test-Path -LiteralPath $vanillaTypesBin -PathType Leaf)
            vanillaVehiclesBinExists = (Test-Path -LiteralPath (Join-Path $vanillaExportDir 'data\vehicles.bin') -PathType Leaf)
            reimportedPlayersBinBytes = (Get-Item -LiteralPath (Join-Path $reimportVanillaDir 'players.bin')).Length
            reimportedWorldObjectsBinBytes = (Get-Item -LiteralPath (Join-Path $reimportVanillaDir 'world_objects.bin')).Length
        }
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
        stage = 'stage12-modded-164446-loopback'
        serverMods = $ServerMods
        clientMods = $clientModArg
        pboParity = $pboParitySummary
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
        persistenceRoundtrip = $persistenceRoundtripSummary
        remainingProcesses = $remProcs
        remainingUdp29402Or29416 = $remUdp
        elapsedSeconds = [math]::Round($sw.Elapsed.TotalSeconds, 2)
        failure = $failure
    }
    $jsonOut = ($doc | ConvertTo-Json -Depth 8) + "`n"
    [IO.File]::WriteAllText($summaryPath, $jsonOut, [Text.UTF8Encoding]::new($false))
    [IO.File]::WriteAllText($receiptPath, $jsonOut, [Text.UTF8Encoding]::new($false))
    Write-Output ($doc | ConvertTo-Json -Compress -Depth 8)
}

$summaryOk = (Test-Path -LiteralPath $summaryPath -PathType Leaf) -and ((Get-Item -LiteralPath $summaryPath).Length -gt 0)
$sigVerOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.verify_signatures -and [int]$dedicatedStoppedSummary.verify_signatures -eq 2)
$pboPassOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.pbo_verifications_passed -and [int]$dedicatedStoppedSummary.pbo_verifications_passed -ge 1)
$pboRejOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.pbo_verifications_rejected -and [int]$dedicatedStoppedSummary.pbo_verifications_rejected -eq 0)
$modsArr = if ($null -eq $dedicatedStoppedSummary) { @() } else { @($dedicatedStoppedSummary.mods_loaded) }
$modsOk = ($modsArr.Count -ge 2 -and @($modsArr | Where-Object { "$_" -match 'CF' }).Count -ge 1 -and @($modsArr | Where-Object { "$_" -match 'VPPAdminTools' }).Count -ge 1)
$hooksOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.enforce_hooks_executed -and [int]$dedicatedStoppedSummary.enforce_hooks_executed -ge 1)
$rpcsOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.mod_rpcs_handled -and [int]$dedicatedStoppedSummary.mod_rpcs_handled -ge 1)
$maxStateOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.max_client_state_reached -and [int]$dedicatedStoppedSummary.max_client_state_reached -ge 9)
$spawnedOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.players_spawned -and [int]$dedicatedStoppedSummary.players_spawned -ge 1)
$remoteOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.remote_players_replicated -and [int]$dedicatedStoppedSummary.remote_players_replicated -ge 1)
$roundtripOk = ($SkipPersistenceRoundtrip -or ($null -ne $persistenceRoundtripSummary -and $persistenceRoundtripSummary.verified))

if (-not $summaryOk -or $failure -or $rustExitCode -ne 0 -or -not $sigVerOk -or -not $pboPassOk -or -not $pboRejOk -or -not $modsOk -or -not $hooksOk -or -not $rpcsOk -or -not $maxStateOk -or -not $spawnedOk -or -not $remoteOk -or -not $roundtripOk -or $null -eq $clientLogSummary -or $clientLogSummary.crashLogs.Count -gt 0 -or $clientLogSummary.pboKickCount -gt 0 -or $clientLogSummary.aabbOverflowCount -gt 0 -or $playersBinBytes -le 0 -or $worldObjectsBinBytes -le 0 -or $remProcs.Count -gt 0 -or $remUdp.Count -gt 0) {
    exit 1
}
