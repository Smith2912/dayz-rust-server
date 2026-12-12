param(
    [string]$EvidenceDir = ((Join-Path (Resolve-Path (Join-Path $PSScriptRoot '..')).Path 'local\evidence\') -f (Get-Date -Format 'yyyyMMdd')),
    [string]$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path,
    [string]$ServerRoot = 'C:\Program Files (x86)\Steam\steamapps\common\DayZServer',
    [string]$ClientDir = 'C:\Program Files (x86)\Steam\steamapps\common\DayZ',
    [string]$BindIp = '127.0.0.1',
    [int]$Port = 29402,
    [int]$QueryPort = 29416,
    [int]$RconPort = 29417,
    [int]$MetricsPort = 29480,
    [int]$PersistenceBackups = 3,
    [int]$SyntheticPeers = 1,
    [int]$DurationSeconds = 110
)

$ErrorActionPreference = 'Stop'

$packagerScript = Join-Path $PSScriptRoot 'package-windows-dropin.ps1'
$clientExe = Join-Path $ClientDir 'DayZ_x64.exe'
$releaseRustExe = Join-Path $RepoRoot 'target\release\dayz-server.exe'
$probeExe = Join-Path $RepoRoot 'target\release\dayz-query-probe.exe'
if (-not (Test-Path -LiteralPath $probeExe -PathType Leaf)) {
    $probeExe = Join-Path $RepoRoot 'target\debug\dayz-query-probe.exe'
}
$keysDir = Join-Path $ServerRoot 'keys'

$evDir = [IO.Path]::GetFullPath($EvidenceDir)
$bundleDir = Join-Path $evDir 'dropin-bundle'
$bundledRustExe = Join-Path $bundleDir 'dayz-server.exe'
$clientProfiles = Join-Path $evDir 'client-profiles'
$serverProfiles = Join-Path $evDir 'server-profiles'
$battleyeDir = Join-Path $serverProfiles 'BattlEye'
$persistenceDir = Join-Path $evDir 'storage_1'
$reimportedDir = Join-Path $evDir 'reimported_storage'
$exportJsonPath = Join-Path $evDir 'export.json'
$playersBinPath = Join-Path $persistenceDir 'players.bin'
$worldObjectsBinPath = Join-Path $persistenceDir 'world_objects.bin'
$cfgPath = Join-Path $evDir 'serverDZ.cfg'
$beCfgPath = Join-Path $battleyeDir 'BEServer_x64.cfg'
$messagesXmlPath = Join-Path $serverProfiles 'messages.xml'
$rustStdout = Join-Path $evDir 'rust-stdout.txt'
$rustStderr = Join-Path $evDir 'rust-stderr.txt'
$readyProbe = Join-Path $evDir 'rust-ready-probe.json'
$healthzPath = Join-Path $evDir 'metrics-healthz.txt'
$metricsLivePath = Join-Path $evDir 'metrics-live.json'
$summaryPath = Join-Path $evDir 'SUMMARY.json'
$receiptPath = Join-Path $evDir 'run-receipt.json'
$appIdFile = Join-Path $evDir 'steam_appid.txt'

$rconPassword = 'Wave13TestRconPassword123'

# Strict pre-flight checks before creating directories or launching processes.
if (Test-Path -LiteralPath $evDir) {
    throw "Evidence directory already exists: $evDir"
}
foreach ($reqPath in @($packagerScript, $releaseRustExe, $probeExe, $clientExe, $ServerRoot, $keysDir)) {
    if (-not (Test-Path -LiteralPath $reqPath)) {
        throw "Required path missing: $reqPath"
    }
}
if (Get-Process -Name 'DayZServer_x64','DayZ_x64','DayZDiag_x64','dayz-server' -ErrorAction SilentlyContinue) {
    throw 'DayZ or dayz-server process already running'
}
$busyUdp = @(Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -in $Port,$QueryPort,$RconPort })
if ($busyUdp.Count -gt 0) {
    throw "UDP $Port, $QueryPort, or $RconPort is already bound"
}
$busyTcp = @(Get-NetTCPConnection -LocalPort $MetricsPort -ErrorAction SilentlyContinue | Where-Object { $_.State -ne 'TimeWait' -and $_.State -ne 'Closed' })
if ($busyTcp.Count -gt 0) {
    throw "TCP $MetricsPort is already bound"
}

# Compile inline C# .NET BERCon v2 UDP helper (avoids PowerShell 5.1 signed-int CRC32 overflow).
if (-not ('DayzWave13BeRconClient' -as [type])) {
    Add-Type -Language CSharp -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.Net;
using System.Net.Sockets;
using System.Text;

public sealed class Wave13BeRconOutcome
{
    public string Command;
    public byte Sequence;
    public bool AckReceived;
    public string ResponseText;
}

public static class DayzWave13BeRconClient
{
    private static readonly uint[] Crc32Table = BuildCrc32Table();

    private static uint[] BuildCrc32Table()
    {
        uint[] table = new uint[256];
        for (uint i = 0; i < 256; i++)
        {
            uint c = i;
            for (int k = 0; k < 8; k++)
            {
                if ((c & 1u) != 0)
                {
                    c = 0xEDB88320u ^ (c >> 1);
                }
                else
                {
                    c = c >> 1;
                }
            }
            table[i] = c;
        }
        return table;
    }

    public static uint ComputeCrc32(byte[] data, int offset, int length)
    {
        uint crc = 0xFFFFFFFFu;
        for (int i = 0; i < length; i++)
        {
            byte b = data[offset + i];
            crc = Crc32Table[(crc ^ b) & 0xFFu] ^ (crc >> 8);
        }
        return crc ^ 0xFFFFFFFFu;
    }

    public static byte[] BuildPacket(byte[] payload)
    {
        byte[] body = new byte[1 + payload.Length];
        body[0] = 0xFF;
        Buffer.BlockCopy(payload, 0, body, 1, payload.Length);
        uint crc = ComputeCrc32(body, 0, body.Length);

        byte[] pkt = new byte[6 + body.Length];
        pkt[0] = 0x42;
        pkt[1] = 0x45;
        pkt[2] = (byte)(crc & 0xFFu);
        pkt[3] = (byte)((crc >> 8) & 0xFFu);
        pkt[4] = (byte)((crc >> 16) & 0xFFu);
        pkt[5] = (byte)((crc >> 24) & 0xFFu);
        Buffer.BlockCopy(body, 0, pkt, 6, body.Length);
        return pkt;
    }

    public static byte[] TryUnpackPayload(byte[] pkt)
    {
        if (pkt == null || pkt.Length < 8) return null;
        if (pkt[0] != 0x42 || pkt[1] != 0x45 || pkt[6] != 0xFF) return null;
        uint expected = (uint)pkt[2] | ((uint)pkt[3] << 8) | ((uint)pkt[4] << 16) | ((uint)pkt[5] << 24);
        uint actual = ComputeCrc32(pkt, 6, pkt.Length - 6);
        if (expected != actual) return null;
        byte[] payload = new byte[pkt.Length - 7];
        Buffer.BlockCopy(pkt, 7, payload, 0, payload.Length);
        return payload;
    }

    private static byte[] ReceiveMatching(UdpClient udp, int timeoutMs)
    {
        udp.Client.ReceiveTimeout = timeoutMs;
        IPEndPoint sender = new IPEndPoint(IPAddress.Any, 0);
        byte[] raw = udp.Receive(ref sender);
        return TryUnpackPayload(raw);
    }

    public static bool TestLogin(string host, int port, string password, int timeoutMs)
    {
        UdpClient udp = new UdpClient();
        try
        {
            IPEndPoint remoteEp = new IPEndPoint(IPAddress.Parse(host), port);
            udp.Connect(remoteEp);
            byte[] pwBytes = Encoding.UTF8.GetBytes(password);
            byte[] payload = new byte[1 + pwBytes.Length];
            payload[0] = 0x00;
            Buffer.BlockCopy(pwBytes, 0, payload, 1, pwBytes.Length);
            byte[] pkt = BuildPacket(payload);
            udp.Send(pkt, pkt.Length);

            byte[] resp = ReceiveMatching(udp, timeoutMs);
            return resp != null && resp.Length >= 2 && resp[0] == 0x00 && resp[1] == 0x01;
        }
        finally
        {
            udp.Close();
        }
    }

    public static Wave13BeRconOutcome[] LoginAndRunCommands(string host, int port, string password, string[] commands, int timeoutMs)
    {
        UdpClient udp = new UdpClient();
        try
        {
            IPEndPoint remoteEp = new IPEndPoint(IPAddress.Parse(host), port);
            udp.Connect(remoteEp);
            byte[] pwBytes = Encoding.UTF8.GetBytes(password);
            byte[] loginPayload = new byte[1 + pwBytes.Length];
            loginPayload[0] = 0x00;
            Buffer.BlockCopy(pwBytes, 0, loginPayload, 1, pwBytes.Length);
            byte[] loginPkt = BuildPacket(loginPayload);
            udp.Send(loginPkt, loginPkt.Length);

            byte[] loginResp = ReceiveMatching(udp, timeoutMs);
            if (loginResp == null || loginResp.Length < 2 || loginResp[0] != 0x00 || loginResp[1] != 0x01)
            {
                throw new InvalidOperationException("BERCon valid-password login was rejected");
            }

            List<Wave13BeRconOutcome> outcomes = new List<Wave13BeRconOutcome>();
            for (int idx = 0; idx < commands.Length; idx++)
            {
                byte seq = (byte)(idx & 0xFF);
                string cmd = commands[idx];
                byte[] cmdBytes = Encoding.ASCII.GetBytes(cmd);
                byte[] cmdPayload = new byte[2 + cmdBytes.Length];
                cmdPayload[0] = 0x01;
                cmdPayload[1] = seq;
                Buffer.BlockCopy(cmdBytes, 0, cmdPayload, 2, cmdBytes.Length);
                byte[] cmdPkt = BuildPacket(cmdPayload);
                udp.Send(cmdPkt, cmdPkt.Length);

                Dictionary<int, byte[]> parts = null;
                int expectedParts = 0;
                string singleText = null;
                bool acked = false;
                DateTime deadline = DateTime.UtcNow.AddMilliseconds(timeoutMs);

                while (DateTime.UtcNow < deadline)
                {
                    int remaining = (int)Math.Max(100, (deadline - DateTime.UtcNow).TotalMilliseconds);
                    byte[] resp = ReceiveMatching(udp, remaining);
                    if (resp == null || resp.Length < 2) continue;

                    if (resp[0] == 0x02)
                    {
                        byte[] ack = BuildPacket(new byte[] { 0x02, resp[1] });
                        udp.Send(ack, ack.Length);
                        continue;
                    }

                    if (resp[0] == 0x01 && resp[1] == seq)
                    {
                        if (resp.Length >= 5 && resp[2] == 0x00)
                        {
                            expectedParts = resp[3];
                            int partIdx = resp[4];
                            if (parts == null) parts = new Dictionary<int, byte[]>();
                            byte[] chunk = new byte[resp.Length - 5];
                            Buffer.BlockCopy(resp, 5, chunk, 0, chunk.Length);
                            parts[partIdx] = chunk;
                            if (expectedParts > 0 && parts.Count >= expectedParts)
                            {
                                List<byte> joined = new List<byte>();
                                for (int p = 0; p < expectedParts; p++)
                                {
                                    byte[] c;
                                    if (parts.TryGetValue(p, out c)) joined.AddRange(c);
                                }
                                singleText = Encoding.UTF8.GetString(joined.ToArray());
                                acked = true;
                                break;
                            }
                        }
                        else
                        {
                            singleText = resp.Length > 2 ? Encoding.UTF8.GetString(resp, 2, resp.Length - 2) : string.Empty;
                            acked = true;
                            break;
                        }
                    }
                }

                Wave13BeRconOutcome item = new Wave13BeRconOutcome();
                item.Command = cmd;
                item.Sequence = seq;
                item.AckReceived = acked;
                item.ResponseText = singleText;
                outcomes.Add(item);
                if (!acked)
                {
                    throw new TimeoutException("BERCon command ACK timeout for: " + cmd);
                }
            }
            return outcomes.ToArray();
        }
        finally
        {
            udp.Close();
        }
    }
}
"@
}

New-Item -Path $evDir -ItemType Directory -Force | Out-Null
New-Item -Path $clientProfiles -ItemType Directory -Force | Out-Null
New-Item -Path $serverProfiles -ItemType Directory -Force | Out-Null
New-Item -Path $battleyeDir -ItemType Directory -Force | Out-Null
New-Item -Path $persistenceDir -ItemType Directory -Force | Out-Null
[IO.File]::WriteAllText($appIdFile, "221100`n", [Text.UTF8Encoding]::new($false))

$serverCfgText = @"
hostname = "Rust DayZ Stage 13 Ops (Loopback)";
password = "";
passwordAdmin = "";
description = "Stage 13 Windows drop-in bundle, HTTP metrics, backup rotation, and JSON export/import";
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
metricsBind = "$BindIp";
metricsPort = $MetricsPort;
persistenceBackups = $PersistenceBackups;

class Missions
{
    class DayZ
    {
        template = "dayzOffline.chernarusplus";
    };
};
"@
[IO.File]::WriteAllText($cfgPath, $serverCfgText.Replace("`r`n", "`n"), [Text.UTF8Encoding]::new($false))

$beCfgText = @"
RConPassword $rconPassword
RConPort $RconPort
RConIP $BindIp
MaxPing 0
RestrictRCon 0
"@
[IO.File]::WriteAllText($beCfgPath, $beCfgText.Replace("`r`n", "`n"), [Text.UTF8Encoding]::new($false))

$messagesXmlText = @"
<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<messages>
    <message>
        <delay>0</delay>
        <onconnect>1</onconnect>
        <text>Welcome to #name</text>
    </message>
    <message>
        <delay>1</delay>
        <repeat>15</repeat>
        <text>Wave 13 ops check on #name</text>
    </message>
</messages>
"@
[IO.File]::WriteAllText($messagesXmlPath, $messagesXmlText.Replace("`r`n", "`n"), [Text.UTF8Encoding]::new($false))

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
$rustHash = $null
$clientHash = (Get-FileHash -LiteralPath $clientExe -Algorithm SHA256).Hash.ToLower()
$cfgHash = (Get-FileHash -LiteralPath $cfgPath -Algorithm SHA256).Hash.ToLower()
$ready = $false
$clientLaunched = $false
$rustForced = $false
$clientForced = $false
$rustExitCode = $null
$clientExitCode = $null
$dropinBundleVerified = $false
$metricsHealthzOk = $false
$metricsJsonOk = $false
$metricsLiveSummary = $null
$probeSummary = $null
$rconSummary = $null
$dedicatedStoppedSummary = $null
$backupFiles = @()
$backupFilesCount = 0
$jsonRoundtripOk = $false
$exportJsonBytes = 0
$reimportedPlayersBinBytes = 0
$reimportedWorldObjectsBinBytes = 0
$playersBinBytes = 0
$worldObjectsBinBytes = 0
$persistenceFiles = @()
$clientLogSummary = $null
$failure = $null
$sw = [Diagnostics.Stopwatch]::StartNew()

try {
    # Step 1: Stage drop-in bundle and verify SHA256SUMS.txt + bundled `dayz-server.exe check`.
    & $packagerScript -OutputDir $bundleDir -RepoRoot $RepoRoot -Force
    if (-not (Test-Path -LiteralPath $bundledRustExe -PathType Leaf)) {
        throw "Bundled dayz-server.exe missing: $bundledRustExe"
    }
    $sumsFile = Join-Path $bundleDir 'SHA256SUMS.txt'
    if (-not (Test-Path -LiteralPath $sumsFile -PathType Leaf)) {
        throw "SHA256SUMS.txt missing in $bundleDir"
    }
    $sumLines = @(Get-Content -LiteralPath $sumsFile | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
    if ($sumLines.Count -lt 6) {
        throw "Expected >= 6 entries in SHA256SUMS.txt, found $($sumLines.Count)"
    }
    foreach ($sumLine in $sumLines) {
        if ($sumLine -notmatch '^([0-9a-f]{64})\s+\*(.+)$') {
            throw "Invalid SHA256SUMS.txt line: $sumLine"
        }
        $expectedHash = $Matches[1]
        $relFile = $Matches[2].Trim()
        $targetFile = Join-Path $bundleDir $relFile
        if (-not (Test-Path -LiteralPath $targetFile -PathType Leaf)) {
            throw "Manifest file missing: $targetFile"
        }
        $actualHash = (Get-FileHash -LiteralPath $targetFile -Algorithm SHA256).Hash.ToLower()
        if ($actualHash -ne $expectedHash) {
            throw "SHA256 mismatch for ${relFile}: expected $expectedHash got $actualHash"
        }
    }

    $checkPsi = [Diagnostics.ProcessStartInfo]::new($bundledRustExe, ('check "{0}"' -f $ServerRoot))
    $checkPsi.UseShellExecute = $false
    $checkPsi.RedirectStandardOutput = $true
    $checkPsi.RedirectStandardError = $true
    $checkProc = [Diagnostics.Process]::Start($checkPsi)
    $checkOut = $checkProc.StandardOutput.ReadToEnd()
    $checkErr = $checkProc.StandardError.ReadToEnd()
    $checkProc.WaitForExit()
    $checkCode = $checkProc.ExitCode
    $checkProc.Dispose()
    if ($checkCode -ne 0) {
        throw "Bundled dayz-server.exe check failed with code $checkCode ($checkErr)"
    }
    $checkJson = $checkOut | ConvertFrom-Json
    if ($checkJson.mode -ne 'offline_check' -or $checkJson.server_ready -ne $false) {
        throw "Unexpected check output from bundled dayz-server.exe: $checkOut"
    }
    $dropinBundleVerified = $true
    $rustHash = (Get-FileHash -LiteralPath $bundledRustExe -Algorithm SHA256).Hash.ToLower()
    Write-Output "Verified drop-in bundle SHA256SUMS.txt and offline check at $([math]::Round($sw.Elapsed.TotalSeconds, 2))s"

    # Step 2: Launch bundled dayz-server.exe run with ops flags.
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
        ('--rcon-port={0}' -f $RconPort)
        ('--rcon-password="{0}"' -f $rconPassword)
        ('--metrics-bind={0}' -f $BindIp)
        ('--metrics-port={0}' -f $MetricsPort)
        ('--persistence-backups={0}' -f $PersistenceBackups)
        ('--synthetic-peers={0}' -f $SyntheticPeers)
        ('--duration-seconds={0}' -f $DurationSeconds)
        ('--server-root="{0}"' -f $ServerRoot)
    ) -join ' '

    $rustChild = Start-Process -FilePath $bundledRustExe -ArgumentList $rustArgs -WorkingDirectory $evDir -WindowStyle Hidden -PassThru `
        -RedirectStandardOutput $rustStdout `
        -RedirectStandardError $rustStderr
    $null = $rustChild.Handle
    $rustPid = $rustChild.Id
    $rustStartedUtc = $rustChild.StartTime.ToUniversalTime().ToString('o')
    Write-Output "Started bundled dayz-server (run --metrics-port=$MetricsPort --persistence-backups=$PersistenceBackups --verify-signatures=2) PID=$rustPid"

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
                        Write-Output "Bundled server ready & A2S_INFO verified at $([math]::Round($sw.Elapsed.TotalSeconds, 2))s"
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

    # Verify invalid BERCon login is rejected before client launch.
    $invalidLoginAccepted = [DayzWave13BeRconClient]::TestLogin($BindIp, $RconPort, 'WrongPasswordWave13', 2500)
    if ($invalidLoginAccepted) {
        throw 'BERCon accepted an invalid RCON password'
    }
    Start-Sleep -Milliseconds 1500

    # Step 3: Launch retail DayZ_x64.exe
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

    $liveProbesRan = $false
    $clientHardCap = [math]::Max(15, $DurationSeconds - 10)
    while (-not $rustChild.HasExited -and ($sw.Elapsed.TotalSeconds - $clientLaunchElapsed) -lt 80 -and $sw.Elapsed.TotalSeconds -lt $clientHardCap) {
        if (-not $liveProbesRan -and ($sw.Elapsed.TotalSeconds - $clientLaunchElapsed) -ge 30) {
            # Live HTTP /healthz + /metrics.json
            $hzResp = Invoke-WebRequest -Uri ("http://{0}:{1}/healthz" -f $BindIp, $MetricsPort) -UseBasicParsing -TimeoutSec 5
            if ($hzResp.StatusCode -eq 200) {
                [IO.File]::WriteAllText($healthzPath, [string]$hzResp.Content, [Text.UTF8Encoding]::new($false))
                $metricsHealthzOk = $true
            } else {
                throw "HTTP /healthz returned status $($hzResp.StatusCode)"
            }

            $mjResp = Invoke-WebRequest -Uri ("http://{0}:{1}/metrics.json" -f $BindIp, $MetricsPort) -UseBasicParsing -TimeoutSec 5
            if ($mjResp.StatusCode -ne 200) {
                throw "HTTP /metrics.json returned status $($mjResp.StatusCode)"
            }
            $mjRaw = [string]$mjResp.Content
            [IO.File]::WriteAllText($metricsLivePath, $mjRaw, [Text.UTF8Encoding]::new($false))
            $mjJson = $mjRaw | ConvertFrom-Json
            $mjTicks = Get-OptionalPropValue -Obj $mjJson -Name 'ticks'
            $mjP99 = Get-OptionalPropValue -Obj $mjJson -Name 'p99_tick_us'
            $mjSigVer = Get-OptionalPropValue -Obj $mjJson -Name 'verify_signatures'
            $mjSpawned = Get-OptionalPropValue -Obj $mjJson -Name 'players_spawned'
            if ($null -eq $mjTicks -or [int64]$mjTicks -le 0 -or $null -eq $mjP99 -or [int]$mjSigVer -ne 2 -or [int]$mjSpawned -lt 1) {
                throw "Live /metrics.json failed assertions: $mjRaw"
            }
            $metricsLiveSummary = $mjJson
            $metricsJsonOk = $true

            # Live BERCon v2 probes (players, admins, bans)
            $cmdResults = [DayzWave13BeRconClient]::LoginAndRunCommands($BindIp, $RconPort, $rconPassword, @('players', 'admins', 'bans'), 3000)
            $rconSummary = [pscustomobject]@{
                invalidPasswordRejected = (-not $invalidLoginAccepted)
                validPasswordAccepted = $true
                commands = @($cmdResults | ForEach-Object {
                    [pscustomobject]@{
                        command = $_.Command
                        sequence = $_.Sequence
                        ackReceived = $_.AckReceived
                        responseLength = $(if ($null -eq $_.ResponseText) { 0 } else { $_.ResponseText.Length })
                        responsePreview = $(if ($null -eq $_.ResponseText) { '' } elseif ($_.ResponseText.Length -gt 240) { $_.ResponseText.Substring(0, 240) } else { $_.ResponseText })
                    }
                })
            }
            $liveProbesRan = $true
            Write-Output "Live HTTP metrics & BERCon v2 (players/admins/bans) verified at $([math]::Round($sw.Elapsed.TotalSeconds, 2))s"
        }
        Start-Sleep -Milliseconds 500
    }

    if (-not $liveProbesRan) {
        throw 'Live HTTP metrics and BERCon probes did not run before client window ended'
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
            rcon_commands_handled = Get-OptionalPropValue -Obj $stoppedRec -Name 'rcon_commands_handled'
            world_objects_persisted = Get-OptionalPropValue -Obj $stoppedRec -Name 'world_objects_persisted'
        }
    }

    # Check storage_1 files + .bak.* backup rotation files.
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
    $backupFiles = @(
        Get-ChildItem -LiteralPath $persistenceDir -Filter '*.bak.*' -File -ErrorAction SilentlyContinue |
        Where-Object { $_.Length -gt 0 } |
        ForEach-Object { $_.Name }
    )
    $backupFilesCount = $backupFiles.Count

    # Step 4: Verify offline export-json -> import-json round-trip using bundled dayz-server.exe.
    $expPsi = [Diagnostics.ProcessStartInfo]::new($bundledRustExe, ('export-json "{0}" "{1}"' -f $persistenceDir, $exportJsonPath))
    $expPsi.UseShellExecute = $false
    $expPsi.RedirectStandardOutput = $true
    $expPsi.RedirectStandardError = $true
    $expProc = [Diagnostics.Process]::Start($expPsi)
    $null = $expProc.StandardOutput.ReadToEnd()
    $expErr = $expProc.StandardError.ReadToEnd()
    $expProc.WaitForExit()
    $expCode = $expProc.ExitCode
    $expProc.Dispose()
    if ($expCode -ne 0 -or -not (Test-Path -LiteralPath $exportJsonPath -PathType Leaf)) {
        throw "export-json failed (exitCode=$expCode): $expErr"
    }
    $exportRaw = [IO.File]::ReadAllText($exportJsonPath, [Text.UTF8Encoding]::UTF8)
    $null = $exportRaw | ConvertFrom-Json
    $exportJsonBytes = (Get-Item -LiteralPath $exportJsonPath).Length

    $impPsi = [Diagnostics.ProcessStartInfo]::new($bundledRustExe, ('import-json "{0}" "{1}"' -f $exportJsonPath, $reimportedDir))
    $impPsi.UseShellExecute = $false
    $impPsi.RedirectStandardOutput = $true
    $impPsi.RedirectStandardError = $true
    $impProc = [Diagnostics.Process]::Start($impPsi)
    $null = $impProc.StandardOutput.ReadToEnd()
    $impErr = $impProc.StandardError.ReadToEnd()
    $impProc.WaitForExit()
    $impCode = $impProc.ExitCode
    $impProc.Dispose()
    if ($impCode -ne 0) {
        throw "import-json failed (exitCode=$impCode): $impErr"
    }
    $reimpPlayers = Join-Path $reimportedDir 'players.bin'
    $reimpWorld = Join-Path $reimportedDir 'world_objects.bin'
    if (Test-Path -LiteralPath $reimpPlayers -PathType Leaf) {
        $reimportedPlayersBinBytes = (Get-Item -LiteralPath $reimpPlayers).Length
    }
    if (Test-Path -LiteralPath $reimpWorld -PathType Leaf) {
        $reimportedWorldObjectsBinBytes = (Get-Item -LiteralPath $reimpWorld).Length
    }
    if ($reimportedPlayersBinBytes -le 0 -or $reimportedWorldObjectsBinBytes -le 0) {
        throw "import-json did not produce non-empty players.bin and world_objects.bin in $reimportedDir"
    }
    $jsonRoundtripOk = $true

    # Step 5: Inspect client logs.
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
    if ($null -eq $dedicatedStoppedSummary.rcon_commands_handled -or [int]$dedicatedStoppedSummary.rcon_commands_handled -lt 2) {
        throw "Expected dedicated_stopped.rcon_commands_handled >= 2, got '$($dedicatedStoppedSummary.rcon_commands_handled)'"
    }
    if ($crashLogs.Count -gt 0) {
        throw "Client crash log(s) detected: $($clientLogSummary.crashLogs -join ', ')"
    }
    if ($aabbOverflowMatches.Count -gt 0) {
        throw "Detected $($aabbOverflowMatches.Count) 'Overflow in AABB' warning(s) in client logs"
    }
    if ($playersBinBytes -le 0 -or $worldObjectsBinBytes -le 0) {
        throw "Missing or empty persistence bin files in $persistenceDir"
    }
    if ($backupFilesCount -lt 1) {
        throw "Expected >= 1 rotated backup (.bak.*) file in $persistenceDir"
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
    $remUdp = @(Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -in $Port,$QueryPort,$RconPort } | ForEach-Object { "$($_.LocalAddress):$($_.LocalPort):$($_.OwningProcess)" })
    $remTcp = @(Get-NetTCPConnection -LocalPort $MetricsPort -ErrorAction SilentlyContinue | Where-Object { $_.State -ne 'TimeWait' -and $_.State -ne 'Closed' } | ForEach-Object { "$($_.LocalAddress):$($_.LocalPort):$($_.State):$($_.OwningProcess)" })

    $doc = [pscustomobject]@{
        stage = 'stage13-ops-and-deployment-164423-loopback'
        dropinBundleDir = $bundleDir
        dropinBundleVerified = $dropinBundleVerified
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
        metricsHealthzOk = $metricsHealthzOk
        metricsJsonOk = $metricsJsonOk
        metricsLive = $metricsLiveSummary
        beRcon = $rconSummary
        dedicatedStopped = $dedicatedStoppedSummary
        clientLogs = $clientLogSummary
        persistenceDir = $persistenceDir
        playersBinBytes = $playersBinBytes
        worldObjectsBinBytes = $worldObjectsBinBytes
        backupFilesCount = $backupFilesCount
        backupFiles = $backupFiles
        jsonRoundtripOk = $jsonRoundtripOk
        exportJsonBytes = $exportJsonBytes
        reimportedPlayersBinBytes = $reimportedPlayersBinBytes
        reimportedWorldObjectsBinBytes = $reimportedWorldObjectsBinBytes
        persistenceFiles = $persistenceFiles
        remainingProcesses = $remProcs
        remainingUdpPorts = $remUdp
        remainingTcpPorts = $remTcp
        elapsedSeconds = [math]::Round($sw.Elapsed.TotalSeconds, 2)
        failure = $failure
    }
    $jsonOut = ($doc | ConvertTo-Json -Depth 8) + "`n"
    [IO.File]::WriteAllText($summaryPath, $jsonOut, [Text.UTF8Encoding]::new($false))
    [IO.File]::WriteAllText($receiptPath, $jsonOut, [Text.UTF8Encoding]::new($false))
    Write-Output ($doc | ConvertTo-Json -Compress -Depth 7)
}

$summaryOk = (Test-Path -LiteralPath $summaryPath -PathType Leaf) -and ((Get-Item -LiteralPath $summaryPath).Length -gt 0)
$sigVerOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.verify_signatures -and [int]$dedicatedStoppedSummary.verify_signatures -eq 2)
$pboPassOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.pbo_verifications_passed -and [int]$dedicatedStoppedSummary.pbo_verifications_passed -ge 1)
$maxStateOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.max_client_state_reached -and [int]$dedicatedStoppedSummary.max_client_state_reached -ge 9)
$spawnedOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.players_spawned -and [int]$dedicatedStoppedSummary.players_spawned -ge 1)
$rconOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.rcon_commands_handled -and [int]$dedicatedStoppedSummary.rcon_commands_handled -ge 2)

if (-not $summaryOk -or $failure -or $rustExitCode -ne 0 -or -not $dropinBundleVerified -or -not $metricsHealthzOk -or -not $metricsJsonOk -or -not $sigVerOk -or -not $pboPassOk -or -not $maxStateOk -or -not $spawnedOk -or -not $rconOk -or $backupFilesCount -lt 1 -or -not $jsonRoundtripOk -or $null -eq $clientLogSummary -or $clientLogSummary.crashLogs.Count -gt 0 -or $clientLogSummary.aabbOverflowCount -gt 0 -or $playersBinBytes -le 0 -or $worldObjectsBinBytes -le 0 -or $remProcs.Count -gt 0 -or $remUdp.Count -gt 0 -or $remTcp.Count -gt 0) {
    exit 1
}
