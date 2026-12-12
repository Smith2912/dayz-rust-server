param(
    [string]$GameBind = '0.0.0.0',
    [int]$GamePort = 2302,
    [int]$QueryPort = 27016,
    [int]$RconPort = 2306,
    [string]$RconPassword = '',
    [int]$MaxPlayers = 8,
    [ValidateSet(0, 1, 2)]
    [int]$VerifySignatures = 2,
    [int]$SyntheticPeers = 0,
    [string]$ServerDir = 'C:\Program Files (x86)\Steam\steamapps\common\DayZServer',
    [string]$ProfileDir = (Join-Path (Resolve-Path (Join-Path $PSScriptRoot '..')).Path 'local\lan-playtest-profile'),
    [string]$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path,
    [string]$Mod = '',
    [string]$ServerMod = '',
    [int]$DurationSeconds = 0,
    [ValidateRange(0, 65535)]
    [int]$MetricsPort = 0
)

$ErrorActionPreference = 'Stop'

$rustExe = Join-Path $RepoRoot 'target\release\dayz-server.exe'
$probeExe = Join-Path $RepoRoot 'target\release\dayz-query-probe.exe'
if (-not (Test-Path -LiteralPath $probeExe -PathType Leaf)) {
    $probeExe = Join-Path $RepoRoot 'target\debug\dayz-query-probe.exe'
}

if (-not (Test-Path -LiteralPath $rustExe -PathType Leaf)) {
    throw "Release binary missing: $rustExe (build with: cargo build --release --offline --locked -p dayz-bootstrap --bin dayz-server)"
}
if (-not (Test-Path -LiteralPath $ServerDir -PathType Container)) {
    throw "DayZServer directory missing: $ServerDir"
}
if ($VerifySignatures -gt 0 -and -not (Test-Path -LiteralPath (Join-Path $ServerDir 'keys') -PathType Container)) {
    throw "Server keys directory missing: $(Join-Path $ServerDir 'keys')"
}
if (Get-Process -Name 'DayZServer_x64','dayz-server' -ErrorAction SilentlyContinue) {
    throw 'DayZServer_x64 or dayz-server process is already running'
}

$checkPorts = @($GamePort, $QueryPort)
if (-not [string]::IsNullOrWhiteSpace($RconPassword)) {
    $checkPorts += $RconPort
}
$busy = @(Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -in $checkPorts })
if ($busy.Count -gt 0) {
    $busyDesc = ($busy | ForEach-Object { "$($_.LocalAddress):$($_.LocalPort):pid=$($_.OwningProcess)" }) -join ', '
    throw "Required UDP port(s) already bound: $busyDesc"
}

$profDir = [IO.Path]::GetFullPath($ProfileDir)
$persistenceDir = Join-Path $profDir 'storage_1'
$battleyeDir = Join-Path $profDir 'BattlEye'
$cfgPath = Join-Path $profDir 'serverDZ.cfg'
$beCfgPath = Join-Path $battleyeDir 'BEServer_x64.cfg'
$appIdFile = Join-Path $profDir 'steam_appid.txt'

New-Item -Path $profDir -ItemType Directory -Force | Out-Null
New-Item -Path $persistenceDir -ItemType Directory -Force | Out-Null
if (-not (Test-Path -LiteralPath $appIdFile -PathType Leaf)) {
    [IO.File]::WriteAllText($appIdFile, "221100`n", [Text.UTF8Encoding]::new($false))
}

if (-not (Test-Path -LiteralPath $cfgPath -PathType Leaf)) {
    $serverCfgText = @"
hostname = "Rust DayZ LAN Playtest";
password = "";
passwordAdmin = "";
description = "2-Player LAN Playtest Server (Rust DayZ Server)";
enableWhitelist = 0;
maxPlayers = $MaxPlayers;
verifySignatures = $VerifySignatures;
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
    Write-Output "Generated LAN serverDZ.cfg at $cfgPath"
} else {
    Write-Output "Using existing serverDZ.cfg at $cfgPath"
}

$rconEnabled = -not [string]::IsNullOrWhiteSpace($RconPassword)
if ($rconEnabled) {
    New-Item -Path $battleyeDir -ItemType Directory -Force | Out-Null
    $beCfgText = @"
RConPassword $RconPassword
RConPort $RconPort
RConIP $GameBind
MaxPing 0
RestrictRCon 0
"@
    [IO.File]::WriteAllText($beCfgPath, $beCfgText.Replace("`r`n", "`n"), [Text.UTF8Encoding]::new($false))
    Write-Output "Wrote BERCon config (port $RconPort) to $beCfgPath"
} else {
    Write-Output "RCON disabled (pass -RconPassword <secret> to enable BERCon on UDP $RconPort)"
}

# Detect non-loopback LAN IPv4 addresses.
$lanIps = @(
    Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue |
    Where-Object {
        $_.IPAddress -notlike '127.*' -and
        $_.IPAddress -notlike '169.254.*' -and
        $_.AddressState -eq 'Preferred'
    } |
    Select-Object -ExpandProperty IPAddress -Unique
)
if ($lanIps.Count -eq 0) {
    $lanIps = @(
        Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue |
        Where-Object { $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '169.254.*' } |
        Select-Object -ExpandProperty IPAddress -Unique
    )
}
$primaryLanIp = if ($lanIps.Count -gt 0) { $lanIps[0] } else { '<YOUR_LAN_IPV4>' }

Write-Output ''
Write-Output '=== LAN Network & Firewall Check (Informational) ==='
if ($lanIps.Count -gt 0) {
    Write-Output ("Detected LAN IPv4 address(es): {0}" -f ($lanIps -join ', '))
} else {
    Write-Output 'No non-loopback LAN IPv4 address detected; verify Ethernet/Wi-Fi adapter.'
}
try {
    $udpRules = @(
        Get-NetFirewallRule -Enabled True -Direction Inbound -Action Allow -ErrorAction SilentlyContinue |
        ForEach-Object {
            $rule = $_
            $pf = Get-NetFirewallPortFilter -AssociatedNetFirewallRule $rule -ErrorAction SilentlyContinue
            if ($null -ne $pf -and $pf.Protocol -eq 'UDP') {
                [pscustomobject]@{
                    Name = $rule.DisplayName
                    LocalPort = $pf.LocalPort
                }
            }
        } | Where-Object {
            $_.LocalPort -eq 'Any' -or $_.LocalPort -contains "$GamePort" -or $_.LocalPort -contains "$QueryPort"
        }
    )
    if ($udpRules.Count -gt 0) {
        Write-Output ("Found {0} enabled inbound Windows Firewall UDP rule(s) matching Any/{1}/{2}." -f $udpRules.Count, $GamePort, $QueryPort)
    } else {
        Write-Output ("No enabled inbound Windows Firewall UDP rule explicitly matched UDP {0}/{1}. If PC #2 cannot connect, allow UDP {0} and {1} in Windows Defender Firewall." -f $GamePort, $QueryPort)
    }
} catch {
    Write-Output ("Firewall check skipped ({0}); ensure inbound UDP {1} and {2} are allowed on Private network." -f $_.Exception.Message, $GamePort, $QueryPort)
}

$rustArgsList = @(
    'run'
    ('-config="{0}"' -f $cfgPath)
    ('-port={0}' -f $GamePort)
    ('--query-port={0}' -f $QueryPort)
    ('--bind-ip={0}' -f $GameBind)
    ('-profiles="{0}"' -f $profDir)
    ('--persistence-dir="{0}"' -f $persistenceDir)
    ('--verify-signatures={0}' -f $VerifySignatures)
    ('--max-players={0}' -f $MaxPlayers)
    ('--synthetic-peers={0}' -f $SyntheticPeers)
    '--steam-auth'
    ('--server-root="{0}"' -f $ServerDir)
)
if ($DurationSeconds -gt 0) {
    $rustArgsList += ('--duration-seconds={0}' -f $DurationSeconds)
}
if ($MetricsPort -gt 0) {
    $rustArgsList += '--metrics-bind=127.0.0.1'
    $rustArgsList += ('--metrics-port={0}' -f $MetricsPort)
}
if ($rconEnabled) {
    $rustArgsList += ('--rcon-port={0}' -f $RconPort)
    $rustArgsList += ('--rcon-password="{0}"' -f $RconPassword)
}
$hasMod = -not [string]::IsNullOrWhiteSpace($Mod)
$hasServerMod = -not [string]::IsNullOrWhiteSpace($ServerMod)
if ($hasMod) {
    $rustArgsList += ('--mod="{0}"' -f $Mod.Trim())
}
if ($hasServerMod) {
    $rustArgsList += ('--server-mod="{0}"' -f $ServerMod.Trim())
}
$rustArgs = $rustArgsList -join ' '

$rustChild = $null
$sw = [Diagnostics.Stopwatch]::StartNew()

try {
    # Launch in the same console (-NoNewWindow) so Ctrl+C reaches dayz-server.exe's SetConsoleCtrlHandler for clean persistence flush.
    $rustChild = Start-Process -FilePath $rustExe -ArgumentList $rustArgs -WorkingDirectory $profDir -NoNewWindow -PassThru
    $null = $rustChild.Handle
    $rustPid = $rustChild.Id
    Write-Output ''
    Write-Output ("Started dayz-server.exe PID={0} on {1} (game={2}, query={3}, verifySignatures={4}, maxPlayers={5})" -f $rustPid, $GameBind, $GamePort, $QueryPort, $VerifySignatures, $MaxPlayers)

    $ready = $false
    while (-not $rustChild.HasExited -and $sw.Elapsed.TotalSeconds -lt 45) {
        $eps = @(Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object { $_.OwningProcess -eq $rustPid })
        $g = @($eps | Where-Object { $_.LocalPort -eq $GamePort })
        $q = @($eps | Where-Object { $_.LocalPort -eq $QueryPort })
        if ($g.Count -ge 1 -and $q.Count -ge 1) {
            if (($GameBind -eq '0.0.0.0' -or $GameBind -eq '127.0.0.1') -and (Test-Path -LiteralPath $probeExe -PathType Leaf)) {
                $pInfo = [Diagnostics.ProcessStartInfo]::new($probeExe, ("127.0.0.1:{0} 2000" -f $QueryPort))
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
                        if ($null -ne $probeJson.result -and $null -ne $probeJson.result.info) {
                            Write-Output ("A2S_INFO verified: name='{0}' map='{1}' players={2}/{3} version='{4}'" -f $probeJson.result.info.name, $probeJson.result.info.map, $probeJson.result.info.players, $probeJson.result.info.max_players, $probeJson.result.info.version)
                            $ready = $true
                            break
                        }
                    } catch { }
                }
            } else {
                $ready = $true
                break
            }
        }
        Start-Sleep -Milliseconds 350
    }

    if (-not $ready) {
        $codeInfo = if ($rustChild.HasExited) { $rustChild.ExitCode } else { 'running' }
        throw "dayz-server failed readiness within 45s (exited=$($rustChild.HasExited) code=$codeInfo)"
    }

    Write-Output ''
    Write-Output '=== 2-Player LAN Playtest Connect Instructions ==='
    $clientModFlag = ''
    if ($hasMod) {
        $modEntries = @($Mod.Split(';') | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne '' })
        $clientWorkshopList = @($modEntries | ForEach-Object {
            if ([IO.Path]::IsPathRooted($_)) { $_ } else { "C:\Program Files (x86)\Steam\steamapps\common\DayZ\!Workshop\$_" }
        }) -join ';'
        $clientModFlag = (' "-mod={0}"' -f $clientWorkshopList)
        Write-Output ("Active client -mod: {0}" -f ($modEntries -join ';'))
    }
    if ($hasServerMod) {
        Write-Output ("Active -serverMod:  {0}" -f $ServerMod.Trim())
    }
    Write-Output ("PC #1 (Host / same machine):  DayZ_x64.exe -connect=127.0.0.1:{0}:{1} -port={0} -nosplash -nopause{2}" -f $GamePort, $QueryPort, $clientModFlag)
    Write-Output ("  or DayZ Launcher Direct Connect: IP = 127.0.0.1   Port = {0}" -f $GamePort)
    Write-Output ("PC #2 (Remote LAN PC):        DayZ_x64.exe -connect={0}:{1}:{2} -port={1} -nosplash -nopause{3}" -f $primaryLanIp, $GamePort, $QueryPort, $clientModFlag)
    Write-Output ("  or DayZ Launcher Direct Connect / CLI: -connect={0} -port={1}{2}" -f $primaryLanIp, $GamePort, $clientModFlag)
    Write-Output ("Persistence directory: {0}" -f $persistenceDir)
    Write-Output 'Press Ctrl+C to shut down gracefully and flush persistence (players.bin + world_objects.bin).'
    Write-Output ''

    while (-not $rustChild.HasExited) {
        Start-Sleep -Milliseconds 300
    }
    Write-Output ("dayz-server.exe exited cleanly with code {0}" -f $rustChild.ExitCode)
} finally {
    if ($null -ne $rustChild) {
        if (-not $rustChild.HasExited) {
            Write-Output 'Waiting up to 15s for graceful persistence flush...'
            $exited = $rustChild.WaitForExit(15000)
            if (-not $exited) {
                Write-Output 'Graceful timeout expired; forcing stop...'
                Stop-Process -Id $rustChild.Id -Force -ErrorAction SilentlyContinue
                $null = $rustChild.WaitForExit(5000)
            }
        }
        $rustChild.Dispose()
    }
}
