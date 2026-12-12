param(
    [string]$OutputDir = (Join-Path (Resolve-Path (Join-Path $PSScriptRoot '..')).Path 'local\dropin-bundle'),
    [string]$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path,
    [string]$TargetDir = '',
    [switch]$Force
)

$ErrorActionPreference = 'Stop'

$binDir = if ([string]::IsNullOrWhiteSpace($TargetDir)) {
    Join-Path $RepoRoot 'target\release'
} else {
    $TargetDir
}
$rustExe = Join-Path $binDir 'dayz-server.exe'
$probeExe = Join-Path $binDir 'dayz-query-probe.exe'
if (-not (Test-Path -LiteralPath $rustExe -PathType Leaf)) {
    throw "Release binary missing: $rustExe (build with: cargo build --release --offline --locked -p dayz-bootstrap --bin dayz-server -p dayz-query --bin dayz-query-probe)"
}
if (-not (Test-Path -LiteralPath $probeExe -PathType Leaf)) {
    throw "Release binary missing: $probeExe (build with: cargo build --release --offline --locked -p dayz-bootstrap --bin dayz-server -p dayz-query --bin dayz-query-probe)"
}
$licenseMit = Join-Path $RepoRoot 'LICENSE-MIT'
$licenseApache = Join-Path $RepoRoot 'LICENSE-APACHE'
if (-not (Test-Path -LiteralPath $licenseMit -PathType Leaf)) {
    throw "License file missing: $licenseMit"
}
if (-not (Test-Path -LiteralPath $licenseApache -PathType Leaf)) {
    throw "License file missing: $licenseApache"
}

$outPath = [IO.Path]::GetFullPath($OutputDir)
if (Test-Path -LiteralPath $outPath) {
    $existingItems = @(Get-ChildItem -LiteralPath $outPath -Force -ErrorAction SilentlyContinue)
    if ($existingItems.Count -gt 0 -and -not $Force) {
        throw "Output directory already exists and is non-empty: $outPath (pass -Force to overwrite)"
    }
} else {
    New-Item -Path $outPath -ItemType Directory -Force | Out-Null
}

$utf8NoBom = [Text.UTF8Encoding]::new($false)

# 1. Copy release binaries and licenses
$destExe = Join-Path $outPath 'dayz-server.exe'
Copy-Item -LiteralPath $rustExe -Destination $destExe -Force
$destProbe = Join-Path $outPath 'dayz-query-probe.exe'
Copy-Item -LiteralPath $probeExe -Destination $destProbe -Force
Copy-Item -LiteralPath $licenseMit -Destination (Join-Path $outPath 'LICENSE-MIT') -Force
Copy-Item -LiteralPath $licenseApache -Destination (Join-Path $outPath 'LICENSE-APACHE') -Force

foreach ($doc in @('AUTH_AND_DISCOVERY.md', 'dayz_be_adapter.h')) {
    Copy-Item -LiteralPath (Join-Path $RepoRoot "docs\$doc") -Destination (Join-Path $outPath $doc) -Force
}

# 2. Stage watchdog launcher (start-rust-dayz-server.ps1)
$watchdogScript = @'
param(
    [string]$ServerRoot = 'C:\Program Files (x86)\Steam\steamapps\common\DayZServer',
    [string]$ConfigPath = '',
    [string]$ProfileDir = '',
    [string]$PersistenceDir = '',
    [string]$BindIp = '0.0.0.0',
    [int]$GamePort = 2302,
    [int]$QueryPort = 27016,
    [switch]$SteamPublic,
    [string]$BattlEyeAdapter = '',
    [ValidateSet(0, 1, 2)]
    [int]$VerifySignatures = 2,
    [int]$MaxPlayers = 60,
    [string]$MetricsBind = '127.0.0.1',
    [int]$MetricsPort = 0,
    [int]$PersistenceBackups = 5,
    [int]$RconPort = 2306,
    [string]$RconPassword = '',
    [string]$Mod = '',
    [string]$ServerMod = '',
    [int]$MaxRestarts = 0,
    [int]$DurationSeconds = 0
)

$ErrorActionPreference = 'Stop'

$exePath = Join-Path $PSScriptRoot 'dayz-server.exe'
if (-not (Test-Path -LiteralPath $exePath -PathType Leaf)) {
    throw "Bundled dayz-server.exe missing: $exePath"
}
if (-not (Test-Path -LiteralPath $ServerRoot -PathType Container)) {
    throw "DayZServer directory missing: $ServerRoot"
}

if ([string]::IsNullOrWhiteSpace($ConfigPath)) {
    $ConfigPath = Join-Path $PSScriptRoot 'serverDZ.sample.cfg'
}
if ([string]::IsNullOrWhiteSpace($ProfileDir)) {
    $ProfileDir = Join-Path $PSScriptRoot 'profiles'
}
if ([string]::IsNullOrWhiteSpace($PersistenceDir)) {
    $PersistenceDir = Join-Path $PSScriptRoot 'storage_1'
}

New-Item -Path $ProfileDir -ItemType Directory -Force | Out-Null
New-Item -Path $PersistenceDir -ItemType Directory -Force | Out-Null

$appIdFile = Join-Path $PSScriptRoot 'steam_appid.txt'
if (-not (Test-Path -LiteralPath $appIdFile -PathType Leaf)) {
    [IO.File]::WriteAllText($appIdFile, "221100`n", [Text.UTF8Encoding]::new($false))
}

$argsList = [System.Collections.Generic.List[string]]::new()
$argsList.Add('run')
$argsList.Add(('-config="{0}"' -f $ConfigPath))
$argsList.Add(('-port={0}' -f $GamePort))
$argsList.Add(('--query-port={0}' -f $QueryPort))
$argsList.Add(('--bind-ip={0}' -f $BindIp))
$argsList.Add(('-profiles="{0}"' -f $ProfileDir))
$argsList.Add(('--persistence-dir="{0}"' -f $PersistenceDir))
$argsList.Add(('--verify-signatures={0}' -f $VerifySignatures))
$argsList.Add(('--max-players={0}' -f $MaxPlayers))
$argsList.Add(('--persistence-backups={0}' -f $PersistenceBackups))
$argsList.Add('--steam-auth')
if ($SteamPublic) {
    $argsList.Add('--steam-public')
}
if (-not [string]::IsNullOrWhiteSpace($BattlEyeAdapter)) {
    $adapterPath = (Resolve-Path -LiteralPath $BattlEyeAdapter).ProviderPath
    $argsList.Add(('--battleye-adapter="{0}"' -f $adapterPath))
}
$argsList.Add(('--server-root="{0}"' -f $ServerRoot))
if ($MetricsPort -gt 0) {
    $argsList.Add(('--metrics-bind={0}' -f $MetricsBind))
    $argsList.Add(('--metrics-port={0}' -f $MetricsPort))
}
if (-not [string]::IsNullOrWhiteSpace($RconPassword)) {
    $argsList.Add(('--rcon-port={0}' -f $RconPort))
    $argsList.Add(('--rcon-password="{0}"' -f $RconPassword))
}
if (-not [string]::IsNullOrWhiteSpace($Mod)) {
    $argsList.Add(('--mod="{0}"' -f $Mod.Trim()))
}
if (-not [string]::IsNullOrWhiteSpace($ServerMod)) {
    $argsList.Add(('--server-mod="{0}"' -f $ServerMod.Trim()))
}
if ($DurationSeconds -gt 0) {
    $argsList.Add(('--duration-seconds={0}' -f $DurationSeconds))
}
$argString = ($argsList.ToArray()) -join ' '

$backoffSec = 2
$restartCount = 0

while ($true) {
    $proc = $null
    $uptimeSw = [Diagnostics.Stopwatch]::StartNew()
    try {
        Write-Output ("[{0}] Starting dayz-server.exe (attempt #{1})..." -f (Get-Date -Format 'o'), ($restartCount + 1))
        $proc = Start-Process -FilePath $exePath -ArgumentList $argString -WorkingDirectory $PSScriptRoot -NoNewWindow -PassThru
        $null = $proc.Handle
        while (-not $proc.HasExited) {
            Start-Sleep -Milliseconds 300
        }
        $exitCode = $proc.ExitCode
    } finally {
        if ($null -ne $proc) {
            if (-not $proc.HasExited) {
                $null = $proc.WaitForExit(15000)
                if (-not $proc.HasExited) {
                    Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
                    $null = $proc.WaitForExit(5000)
                }
            }
            $proc.Dispose()
        }
    }

    if ($exitCode -eq 0) {
        Write-Output ("[{0}] dayz-server.exe exited cleanly (code 0); stopping watchdog." -f (Get-Date -Format 'o'))
        break
    }

    if ($uptimeSw.Elapsed.TotalSeconds -ge 60) {
        $backoffSec = 2
    }
    $restartCount++
    if ($MaxRestarts -gt 0 -and $restartCount -gt $MaxRestarts) {
        throw "dayz-server.exe crashed (exitCode=$exitCode) and exceeded MaxRestarts=$MaxRestarts"
    }

    Write-Warning ("[{0}] dayz-server.exe exited abnormally (code={1}); restarting in {2}s..." -f (Get-Date -Format 'o'), $exitCode, $backoffSec)
    Start-Sleep -Seconds $backoffSec
    $backoffSec = [math]::Min(30, $backoffSec * 2)
}
'@
$destWatchdog = Join-Path $outPath 'start-rust-dayz-server.ps1'
[IO.File]::WriteAllText($destWatchdog, $watchdogScript.Replace("`r`n", "`n"), $utf8NoBom)

# 3. Stage non-mutating Windows service / Task Scheduler helper (install-windows-service.ps1)
$serviceScript = @'
param(
    [string]$ServiceName = 'RustDayZServer',
    [string]$ServerRoot = 'C:\Program Files (x86)\Steam\steamapps\common\DayZServer',
    [string]$ConfigPath = '',
    [switch]$UseNssm,
    [switch]$Apply
)

$ErrorActionPreference = 'Stop'

$launcherPath = Join-Path $PSScriptRoot 'start-rust-dayz-server.ps1'
if ([string]::IsNullOrWhiteSpace($ConfigPath)) {
    $ConfigPath = Join-Path $PSScriptRoot 'serverDZ.sample.cfg'
}

$psArgs = ('-NoProfile -ExecutionPolicy Bypass -File "{0}" -ServerRoot "{1}" -ConfigPath "{2}"' -f $launcherPath, $ServerRoot, $ConfigPath)

Write-Output '=== Windows Task Scheduler Command ==='
$schtasksCmd = ('schtasks.exe /Create /TN "{0}" /TR "powershell.exe {1}" /SC ONSTART /RU SYSTEM /RL HIGHEST /F' -f $ServiceName, $psArgs.Replace('"', '\"'))
Write-Output $schtasksCmd

Write-Output ''
Write-Output '=== NSSM Windows Service Commands ==='
$nssmInstall = ('nssm.exe install "{0}" "powershell.exe" {1}' -f $ServiceName, $psArgs)
$nssmDir = ('nssm.exe set "{0}" AppDirectory "{1}"' -f $ServiceName, $PSScriptRoot)
$nssmStop = ('nssm.exe set "{0}" AppStopMethodConsole 15000' -f $ServiceName)
Write-Output $nssmInstall
Write-Output $nssmDir
Write-Output $nssmStop

if (-not $Apply) {
    Write-Output ''
    Write-Output 'Dry-run only (no system state modified). Re-run with -Apply to register.'
    exit 0
}

if ($UseNssm) {
    $nssm = Get-Command 'nssm.exe' -ErrorAction SilentlyContinue
    if ($null -eq $nssm) {
        throw 'nssm.exe not found on PATH'
    }
    & $nssm.Source install $ServiceName 'powershell.exe' $psArgs
    if ($LASTEXITCODE -ne 0) { throw "nssm install failed with exit code $LASTEXITCODE" }
    & $nssm.Source set $ServiceName AppDirectory $PSScriptRoot
    & $nssm.Source set $ServiceName AppStopMethodConsole 15000
    Write-Output "Registered NSSM service '$ServiceName'."
} else {
    & schtasks.exe /Create /TN $ServiceName /TR "powershell.exe $psArgs" /SC ONSTART /RU SYSTEM /RL HIGHEST /F
    if ($LASTEXITCODE -ne 0) { throw "schtasks /Create failed with exit code $LASTEXITCODE" }
    Write-Output "Registered Scheduled Task '$ServiceName'."
}
'@
$destService = Join-Path $outPath 'install-windows-service.ps1'
[IO.File]::WriteAllText($destService, $serviceScript.Replace("`r`n", "`n"), $utf8NoBom)

# 4. Stage sample serverDZ.cfg and BEServer_x64.cfg
$sampleServerCfg = @'
hostname = "Rust DayZ Dedicated Server";
password = "";
passwordAdmin = "";
description = "Rust DayZ Server Drop-In Deployment";
enableWhitelist = 0;
maxPlayers = 60;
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

// Wave 13 Ops & Persistence settings
metricsBind = "127.0.0.1";
metricsPort = 29480;
persistenceBackups = 5;
maxPing = 0;

class Missions
{
    class DayZ
    {
        template = "dayzOffline.chernarusplus";
    };
};
'@
$destServerCfg = Join-Path $outPath 'serverDZ.sample.cfg'
[IO.File]::WriteAllText($destServerCfg, $sampleServerCfg.Replace("`r`n", "`n"), $utf8NoBom)

$sampleBeCfg = @'
RConPassword CHANGE_ME_BEFORE_PRODUCTION
RConPort 2306
RConIP 127.0.0.1
MaxPing 0
RestrictRCon 0
'@
$destBeCfg = Join-Path $outPath 'BEServer_x64.sample.cfg'
[IO.File]::WriteAllText($destBeCfg, $sampleBeCfg.Replace("`r`n", "`n"), $utf8NoBom)

# 5. Stage README_DROPIN.md
$readmeDropin = @'
# Rust DayZ Server — Windows Drop-In Bundle

Standalone drop-in deployment package for `dayz-server.exe` targeting retail **DayZ `1.30.164446`**.

## Contents

- `dayz-server.exe` — Release dedicated server binary (`check`, `observe`, `run`, `export-json`, `import-json`)
- `dayz-query-probe.exe` — Loopback UDP `A2S_INFO` probe
- `start-rust-dayz-server.ps1` — Crash-restart watchdog launcher (2s..30s exponential backoff, clean `Ctrl+C` flush)
- `install-windows-service.ps1` — Task Scheduler / NSSM registration helper (dry-run unless `-Apply` is passed)
- `serverDZ.sample.cfg` — Sample server config (`verifySignatures = 2`, `metricsPort = 29480`, `persistenceBackups = 5`)
- `BEServer_x64.sample.cfg` — Sample BattlEye RCON v2 config (replace `RConPassword` before enabling RCON)
- `LICENSE-MIT` / `LICENSE-APACHE` — Dual open-source license files
- `SHA256SUMS.txt` — SHA-256 verification manifest for all staged bundle files

## Quick Start

1. Copy `serverDZ.sample.cfg` to `serverDZ.cfg` (and if enabling RCON, copy `BEServer_x64.sample.cfg` to `profiles\BattlEye\BEServer_x64.cfg` with a strong password).
2. Ensure your legal Steam **DayZ Server** installation (`C:\Program Files (x86)\Steam\steamapps\common\DayZServer`) is present for game assets (`dta/`, `addons/`, `mpmissions/`, `steamclient64.dll`).
3. Run offline validation:
   ```powershell
   .\dayz-server.exe check "C:\Program Files (x86)\Steam\steamapps\common\DayZServer"
   ```
4. Start with watchdog:
   ```powershell
   powershell -NoProfile -ExecutionPolicy Bypass -File .\start-rust-dayz-server.ps1 `
     -ConfigPath .\serverDZ.cfg -MetricsPort 29480 -PersistenceBackups 5
   ```
   Optional mods: `-Mod "@CF;@VPPAdminTools"` and `-ServerMod "@MyServerMod"`.
5. Verify query discovery:
   ```powershell
   .\dayz-query-probe.exe 127.0.0.1:27016
   ```
6. Connect via **DayZ Launcher** (**LAN** tab or **Direct Connect** `127.0.0.1:2302`) with **BattlEye disabled** for the default configuration. See [Authentication and Community discovery](AUTH_AND_DISCOVERY.md) before using `-SteamPublic` or `-BattlEyeAdapter`. A licensed adapter must be supplied separately.

## Live HTTP Metrics & Persistence Backups

- `http://127.0.0.1:29480/healthz` -> HTTP 200 readiness check
- `http://127.0.0.1:29480/metrics.json` -> Live JSON server metrics
- Persistence writes `storage_1\players.bin` and `storage_1\world_objects.bin` with `.bak.1..N` atomic backup rotation.
- JSON backup/migration:
  ```powershell
  .\dayz-server.exe export-json .\storage_1 .\backup.json
  .\dayz-server.exe import-json .\backup.json .\restored_storage_1
  ```
'@
$destReadme = Join-Path $outPath 'README_DROPIN.md'
[IO.File]::WriteAllText($destReadme, $readmeDropin.Replace("`r`n", "`n"), $utf8NoBom)

# 6. Write SHA256SUMS.txt covering all staged files
$stagedNames = @(
    'dayz-server.exe'
    'dayz-query-probe.exe'
    'start-rust-dayz-server.ps1'
    'install-windows-service.ps1'
    'serverDZ.sample.cfg'
    'BEServer_x64.sample.cfg'
    'README_DROPIN.md'
    'AUTH_AND_DISCOVERY.md'
    'dayz_be_adapter.h'
    'LICENSE-MIT'
    'LICENSE-APACHE'
)
$sumLines = foreach ($name in $stagedNames) {
    $filePath = Join-Path $outPath $name
    $hash = (Get-FileHash -LiteralPath $filePath -Algorithm SHA256).Hash.ToLower()
    "{0} *{1}" -f $hash, $name
}
$destSums = Join-Path $outPath 'SHA256SUMS.txt'
[IO.File]::WriteAllText($destSums, ($sumLines -join "`n") + "`n", $utf8NoBom)

Write-Output ("Staged Windows drop-in bundle in '{0}' ({1} files + SHA256SUMS.txt)" -f $outPath, $stagedNames.Count)
