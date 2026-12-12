param(
    [string]$EvidenceDir = ((Join-Path (Resolve-Path (Join-Path $PSScriptRoot '..')).Path 'local\evidence\') -f (Get-Date -Format 'yyyyMMdd')),
    [string]$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path,
    [string]$ServerRoot = 'C:\Program Files (x86)\Steam\steamapps\common\DayZServer',
    [string]$ClientDir = 'C:\Program Files (x86)\Steam\steamapps\common\DayZ',
    [string]$BindIp = '127.0.0.1',
    [int]$Port = 29402,
    [int]$QueryPort = 29416,
    [int]$RconPort = 29417,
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
$battleyeDir = Join-Path $serverProfiles 'BattlEye'
$persistenceDir = Join-Path $evDir 'storage_1'
$playersBinPath = Join-Path $persistenceDir 'players.bin'
$worldObjectsBinPath = Join-Path $persistenceDir 'world_objects.bin'
$cfgPath = Join-Path $evDir 'serverDZ.cfg'
$beCfgPath = Join-Path $battleyeDir 'BEServer_x64.cfg'
$messagesXmlPath = Join-Path $serverProfiles 'messages.xml'
$banTxtPath = Join-Path $serverProfiles 'ban.txt'
$whitelistTxtPath = Join-Path $serverProfiles 'whitelist.txt'
$rustStdout = Join-Path $evDir 'rust-stdout.txt'
$rustStderr = Join-Path $evDir 'rust-stderr.txt'
$readyProbe = Join-Path $evDir 'rust-ready-probe.json'
$summaryPath = Join-Path $evDir 'SUMMARY.json'
$receiptPath = Join-Path $evDir 'run-receipt.json'
$appIdFile = Join-Path $evDir 'steam_appid.txt'

# Ephemeral test-only RCON password (never written to stock DayZServer directory).
$rconPassword = 'Wave9TestRconPassword123'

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
$busy = @(Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -in $Port,$QueryPort,$RconPort })
if ($busy.Count -gt 0) {
    throw "UDP $Port, $QueryPort, or $RconPort is already bound"
}

# Compile inline C# .NET BERCon v2 UDP helper (avoids PowerShell 5.1 signed-int CRC32 overflow).
if (-not ('DayzWave9BeRconClient' -as [type])) {
    Add-Type -Language CSharp -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.Net;
using System.Net.Sockets;
using System.Text;

public sealed class BeRconCommandOutcome
{
    public string Command;
    public byte Sequence;
    public bool AckReceived;
    public string ResponseText;
}

public static class DayzWave9BeRconClient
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

    private static byte[] ReceiveMatching(UdpClient udp, IPEndPoint remoteEp, int timeoutMs)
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

            byte[] resp = ReceiveMatching(udp, remoteEp, timeoutMs);
            return resp != null && resp.Length >= 2 && resp[0] == 0x00 && resp[1] == 0x01;
        }
        finally
        {
            udp.Close();
        }
    }

    public static BeRconCommandOutcome[] LoginAndRunCommands(string host, int port, string password, string[] commands, int timeoutMs)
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

            byte[] loginResp = ReceiveMatching(udp, remoteEp, timeoutMs);
            if (loginResp == null || loginResp.Length < 2 || loginResp[0] != 0x00 || loginResp[1] != 0x01)
            {
                throw new InvalidOperationException("BERCon valid-password login was rejected");
            }

            List<BeRconCommandOutcome> outcomes = new List<BeRconCommandOutcome>();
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
                    byte[] resp = ReceiveMatching(udp, remoteEp, remaining);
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

                BeRconCommandOutcome item = new BeRconCommandOutcome();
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
hostname = "Rust DayZ Stage 9 Production (Loopback)";
password = "";
passwordAdmin = "";
description = "Stage 9 production ops, sigVer=2, BERCon, and scheduled messages loopback";
enableWhitelist = 0;
maxPlayers = 4;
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
        <repeat>10</repeat>
        <text>Wave 9 scheduled check on #name</text>
    </message>
</messages>
"@
[IO.File]::WriteAllText($messagesXmlPath, $messagesXmlText.Replace("`r`n", "`n"), [Text.UTF8Encoding]::new($false))
[IO.File]::WriteAllText($banTxtPath, "// Ephemeral Wave 9 ban list`n76561198000000001 // test dummy ban`n", [Text.UTF8Encoding]::new($false))
[IO.File]::WriteAllText($whitelistTxtPath, "// Ephemeral Wave 9 whitelist (enableWhitelist=0)`n", [Text.UTF8Encoding]::new($false))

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
$rconSummary = $null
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
    Write-Output "Started release dayz-server (run --verify-signatures=2 --duration-seconds=$DurationSeconds --steam-auth) PID=$rustPid"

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

    # Verify BERCon v2 rejects invalid password before client launch (with brief backoff margin before valid login).
    $invalidLoginAccepted = [DayzWave9BeRconClient]::TestLogin($BindIp, $RconPort, 'WrongPasswordWave9', 2500)
    if ($invalidLoginAccepted) {
        throw 'BERCon accepted an invalid RCON password'
    }
    Start-Sleep -Milliseconds 1500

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

    # Wait for client connection/spawn before exercising authenticated RCON commands.
    $rconRan = $false
    $clientHardCap = [math]::Max(15, $DurationSeconds - 10)
    while (-not $rustChild.HasExited -and ($sw.Elapsed.TotalSeconds - $clientLaunchElapsed) -lt 80 -and $sw.Elapsed.TotalSeconds -lt $clientHardCap) {
        if (-not $rconRan -and ($sw.Elapsed.TotalSeconds - $clientLaunchElapsed) -ge 25) {
            $cmdResults = [DayzWave9BeRconClient]::LoginAndRunCommands($BindIp, $RconPort, $rconPassword, @('players', 'say -1 Wave9LiveCheck'), 3000)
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
            $rconRan = $true
            Write-Output "BERCon v2 live commands verified at $([math]::Round($sw.Elapsed.TotalSeconds, 2))s"
        }
        Start-Sleep -Milliseconds 500
    }
    if (-not $rconRan) {
        $cmdResults = [DayzWave9BeRconClient]::LoginAndRunCommands($BindIp, $RconPort, $rconPassword, @('players', 'say -1 Wave9LiveCheck'), 3000)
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
            creatures_spawned = Get-OptionalPropValue -Obj $stoppedRec -Name 'creatures_spawned'
            ai_ticks = Get-OptionalPropValue -Obj $stoppedRec -Name 'ai_ticks'
            world_objects_persisted = Get-OptionalPropValue -Obj $stoppedRec -Name 'world_objects_persisted'
            combat_events = Get-OptionalPropValue -Obj $stoppedRec -Name 'combat_events'
            rcon_commands_handled = Get-OptionalPropValue -Obj $stoppedRec -Name 'rcon_commands_handled'
            scheduled_messages_sent = Get-OptionalPropValue -Obj $stoppedRec -Name 'scheduled_messages_sent'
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
    if ($null -eq $dedicatedStoppedSummary.inputs_received -or [int]$dedicatedStoppedSummary.inputs_received -lt 1) {
        throw "Expected dedicated_stopped.inputs_received >= 1, got '$($dedicatedStoppedSummary.inputs_received)'"
    }
    if ($null -eq $dedicatedStoppedSummary.rcon_commands_handled -or [int]$dedicatedStoppedSummary.rcon_commands_handled -lt 2) {
        throw "Expected dedicated_stopped.rcon_commands_handled >= 2, got '$($dedicatedStoppedSummary.rcon_commands_handled)'"
    }
    if ($null -eq $dedicatedStoppedSummary.scheduled_messages_sent -or [int]$dedicatedStoppedSummary.scheduled_messages_sent -lt 1) {
        throw "Expected dedicated_stopped.scheduled_messages_sent >= 1, got '$($dedicatedStoppedSummary.scheduled_messages_sent)'"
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
    $remUdp = @(Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -in $Port,$QueryPort,$RconPort } | ForEach-Object { "$($_.LocalAddress):$($_.LocalPort):$($_.OwningProcess)" })

    $doc = [pscustomobject]@{
        stage = 'stage9-production-164423-loopback'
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
        beRcon = $rconSummary
        queryProbe = $probeSummary
        dedicatedStopped = $dedicatedStoppedSummary
        clientLogs = $clientLogSummary
        persistenceDir = $persistenceDir
        playersBinBytes = $playersBinBytes
        worldObjectsBinBytes = $worldObjectsBinBytes
        persistenceFiles = $persistenceFiles
        remainingProcesses = $remProcs
        remainingUdpPorts = $remUdp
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
$inputsOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.inputs_received -and [int]$dedicatedStoppedSummary.inputs_received -ge 1)
$rconOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.rcon_commands_handled -and [int]$dedicatedStoppedSummary.rcon_commands_handled -ge 2)
$schedMsgOk = ($null -ne $dedicatedStoppedSummary -and $null -ne $dedicatedStoppedSummary.scheduled_messages_sent -and [int]$dedicatedStoppedSummary.scheduled_messages_sent -ge 1)

if (-not $summaryOk -or $failure -or $rustExitCode -ne 0 -or -not $sigVerOk -or -not $pboPassOk -or -not $maxStateOk -or -not $inputsOk -or -not $rconOk -or -not $schedMsgOk -or $null -eq $clientLogSummary -or $clientLogSummary.crashLogs.Count -gt 0 -or $clientLogSummary.entityCreatedCount -eq 0 -or $clientLogSummary.scriptSyncEventsCount -eq 0 -or $clientLogSummary.aabbOverflowCount -gt 0 -or $playersBinBytes -le 0 -or $worldObjectsBinBytes -le 0 -or $remProcs.Count -gt 0 -or $remUdp.Count -gt 0) {
    exit 1
}
