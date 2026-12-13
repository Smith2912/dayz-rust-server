"""Run isolated Linux server processes with synthetic, temporary mission data."""

import argparse
import json
import shutil
import signal
import socket
import struct
import subprocess
import tempfile
import time
from pathlib import Path
from urllib.request import urlopen


def port(kind):
    with socket.socket(socket.AF_INET, kind) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def query_map(port):
    request = b"\xff" * 4 + b"TSource Engine Query\0"
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.settimeout(3)
        sock.connect(("127.0.0.1", port))
        sock.send(request)
        reply = sock.recv(4096)
        if reply.startswith(b"\xff" * 4 + b"A"):
            sock.send(request + reply[5:9])
            reply = sock.recv(4096)
        assert reply.startswith(b"\xff" * 4 + b"I"), reply
        return reply[6:].split(b"\0")[1].decode()


def fixture(root, template):
    mission = root / "mpmissions" / f"dayzOffline.{template}"
    mission.mkdir(parents=True)
    (root / "addons").mkdir()
    (root / "serverDZ.cfg").write_text(
        'hostname="Linux QA"; maxPlayers=120; verifySignatures=0; '
        'class Missions { class DayZ { template="dayzOffline.' + template + '"; }; };'
    )
    (mission / "types.xml").write_text("<types/>")
    (mission / "cfgplayerspawnpoints.xml").write_text(
        """<playerspawnpoints>
  <fresh>
    <spawn_params>
      <min_dist_infected>30.0</min_dist_infected>
      <max_dist_infected>70.0</max_dist_infected>
      <min_dist_player>25.0</min_dist_player>
      <max_dist_player>70.0</max_dist_player>
      <min_dist_static>0.5</min_dist_static>
      <max_dist_static>2.0</max_dist_static>
    </spawn_params>
    <generator_params>
      <grid_density>4</grid_density>
      <grid_width>40.0</grid_width>
      <grid_height>40.0</grid_height>
      <min_dist_static>0.5</min_dist_static>
      <max_dist_static>2.0</max_dist_static>
      <min_steepness>-45.0</min_steepness>
      <max_steepness>45.0</max_steepness>
    </generator_params>
    <group_params>
      <enablegroups>true</enablegroups>
      <groups_as_regular>false</groups_as_regular>
      <lifetime>360.0</lifetime>
      <counter>-1</counter>
    </group_params>
"""
        '<generator_posbubbles><group name="test">'
        '<pos x="20000" y="10" z="1200"/><pos x="1200" y="10" z="1200"/>'
        '</group></generator_posbubbles></fresh></playerspawnpoints>'
    )
    if template == "island":
        addons = root / "!Workshop" / "@Island" / "Addons"
        addons.mkdir(parents=True)
        header = struct.pack("<4sI8sBIIIIf", b"OPRW", 32, b"0FNE\1", 0, 8, 2, 16, 4, 3000.)
        (addons / "Island.WRP").write_bytes(header + bytes(23) + struct.pack("<64f", *([10.] * 64)))
        return ["-mod=@Island"]
    if template == "custom":
        return ["--world-size=24000x4096"]
    return []


def check_startup_rejections(server):
    # Supplying a missing map must never silently select the Chernarus extent.
    cases = [
        ("unknown", [], "no readable unknown.wrp"),
        ("island", ["--world-size=6000x24000"], "conflicts with loaded terrain"),
        ("enoch", ["--steam-auth"], "libsteam_api.so"),
    ]
    for template, extra, message in cases:
        with tempfile.TemporaryDirectory(prefix="dayz-reject-") as directory:
            root = Path(directory)
            game = port(socket.SOCK_DGRAM)
            query = port(socket.SOCK_DGRAM)
            while query == game:
                query = port(socket.SOCK_DGRAM)
            cmd = [
                str(server.resolve()), "run", "--bind-ip=127.0.0.1",
                f"-port={game}", f"--query-port={query}", "--duration-seconds=2",
                *fixture(root, template), *extra, directory,
            ]
            result = subprocess.run(cmd, cwd=root, capture_output=True, text=True, timeout=15)
            assert result.returncode != 0 and message in result.stderr, result


def run(args, template, expected, size, stop):
    with tempfile.TemporaryDirectory(prefix="dayz-smoke-") as directory:
        root = Path(directory)
        game, query = port(socket.SOCK_DGRAM), port(socket.SOCK_DGRAM)
        while query == game:
            query = port(socket.SOCK_DGRAM)
        metrics = port(socket.SOCK_STREAM)
        cmd = [
            str(args.server.resolve()), "run", f"-port={game}", f"--query-port={query}",
            f"--metrics-port={metrics}", "--bind-ip=127.0.0.1", "--metrics-bind=127.0.0.1",
            f"--synthetic-peers={args.peers}", "--verify-signatures=0",
            f"--duration-seconds={args.seconds + 30 if stop else args.seconds}",
            *fixture(root, template), str(root),
        ]
        with subprocess.Popen(cmd, cwd=root, stdout=subprocess.PIPE, text=True) as proc:
            try:
                base = f"http://127.0.0.1:{metrics}"
                deadline = time.monotonic() + 20
                while True:
                    try:
                        with urlopen(base + "/healthz", timeout=2) as response:
                            assert json.load(response)["server_ready"]
                        break
                    except OSError:
                        if proc.poll() is not None:
                            raise RuntimeError(f"server exited at startup with {proc.returncode}") from None
                        if time.monotonic() >= deadline:
                            raise
                        time.sleep(0.05)
                assert query_map(query) == expected
                with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
                    sock.sendto(bytes(3000), ("127.0.0.1", game))
                time.sleep(1.2)
                with urlopen(base + "/metrics", timeout=3) as response:
                    metrics_text = response.read().decode().splitlines()
                    assert f"dayz_synthetic_peers {args.peers}" in metrics_text
                    assert "dayz_players_online 0" in metrics_text
                if stop:
                    time.sleep(args.seconds - 1.2)
                    proc.send_signal(stop)
                logs, _ = proc.communicate(timeout=args.seconds + 10)
                assert proc.returncode == 0, logs
            finally:
                if proc.poll() is None:
                    proc.kill()
        records = [json.loads(line) for line in logs.splitlines()]
        start, end = records[0], records[-1]
        assert start["mode"] == "dedicated_run" and start["world_size_m"] == size, start
        assert start["terrain_loaded"] == (template == "island")
        assert end["mode"] == "dedicated_stopped" and end["ticks"] > 0, end
        assert end["graceful_shutdown_reason"] == ("ctrl_c" if stop else "duration_elapsed")
        assert end["synthetic_peers"] == args.peers
        print(json.dumps(dict(world=expected, bounds=size, peers=args.peers,
                              shutdown=stop.name if stop else "timer", ticks=end["ticks"],
                              p99_us=end["p99_tick_us"], max_us=end["max_tick_us"])), flush=True)


STEAM_LOOPBACK_STUB_C = r"""
#include <stdint.h>

typedef struct {
    int32_t m_hSteamUser;
    int32_t m_iCallback;
    uint8_t *m_pubParam;
    int32_t m_cubParam;
} CallbackMsgT;

#pragma pack(push, 4)
typedef struct {
    uint64_t m_SteamID;
    int32_t m_eAuthSessionResponse;
    uint64_t m_OwnerSteamID;
} ValidateAuthTicketResponseT;
#pragma pack(pop)

static ValidateAuthTicketResponseT g_queue[256];
static uint32_t g_head = 0, g_tail = 0;
static ValidateAuthTicketResponseT g_active;
static int g_dummy_iface = 1;

uint8_t SteamInternal_GameServer_Init(uint32_t ip, uint16_t sp, uint16_t gp, uint16_t qp, int32_t mode, const char *ver) {
    (void)ip; (void)sp; (void)gp; (void)qp; (void)mode; (void)ver;
    g_head = 0; g_tail = 0;
    return 1;
}
void *SteamAPI_SteamGameServer_v015(void) { return &g_dummy_iface; }
int32_t SteamGameServer_GetHSteamPipe(void) { return 1; }
void SteamGameServer_Shutdown(void) {}
void SteamAPI_ISteamGameServer_SetProduct(void *s, const char *v) { (void)s; (void)v; }
void SteamAPI_ISteamGameServer_SetModDir(void *s, const char *v) { (void)s; (void)v; }
void SteamAPI_ISteamGameServer_SetDedicatedServer(void *s, uint8_t v) { (void)s; (void)v; }
void SteamAPI_ISteamGameServer_SetGameDescription(void *s, const char *v) { (void)s; (void)v; }
void SteamAPI_ISteamGameServer_LogOnAnonymous(void *s) { (void)s; }
uint8_t SteamAPI_ISteamGameServer_BLoggedOn(void *s) { (void)s; return 1; }
uint64_t SteamAPI_ISteamGameServer_GetSteamID(void *s) { (void)s; return 0x0140000100000042ULL; }
uint8_t SteamAPI_ISteamGameServer_BSecure(void *s) { (void)s; return 0; }
int32_t SteamAPI_ISteamGameServer_BeginAuthSession(void *s, const void *t, int32_t len, uint64_t sid) {
    (void)s; (void)t; (void)len;
    if (g_tail - g_head < 256) {
        ValidateAuthTicketResponseT *slot = &g_queue[g_tail++ & 255];
        slot->m_SteamID = sid;
        slot->m_eAuthSessionResponse = 0;
        slot->m_OwnerSteamID = sid;
    }
    return 0;
}
void SteamAPI_ISteamGameServer_EndAuthSession(void *s, uint64_t sid) { (void)s; (void)sid; }
void SteamAPI_ManualDispatch_Init(void) {}
void SteamAPI_ManualDispatch_RunFrame(int32_t pipe) { (void)pipe; }
uint8_t SteamAPI_ManualDispatch_GetNextCallback(int32_t pipe, CallbackMsgT *out) {
    (void)pipe;
    if (g_head == g_tail) return 0;
    g_active = g_queue[g_head++ & 255];
    out->m_hSteamUser = 0;
    out->m_iCallback = 143;
    out->m_pubParam = (uint8_t *)&g_active;
    out->m_cubParam = (int32_t)sizeof(ValidateAuthTicketResponseT);
    return 1;
}
void SteamAPI_ManualDispatch_FreeLastCallback(int32_t pipe) { (void)pipe; }
"""


def build_loopback_steam_stub(root: Path) -> Path:
    src = root / "steam_loopback_stub.c"
    so = root / "libsteam_api.so"
    src.write_text(STEAM_LOOPBACK_STUB_C)
    res = subprocess.run(
        ["cc", "-shared", "-fPIC", "-O2", str(src), "-o", str(so)],
        capture_output=True,
        text=True,
        timeout=20,
    )
    assert res.returncode == 0, f"failed to compile loopback libsteam_api.so: {res.stderr}"
    return so


def resolve_sim_client(args) -> Path:
    if args.sim_client is not None:
        cand = args.sim_client.resolve()
        if not cand.is_file():
            raise FileNotFoundError(f"sim_session_client binary not found at {cand}")
        return cand
    server_dir = args.server.resolve().parent
    candidates = [
        server_dir / "sim_session_client",
        server_dir / "examples" / "sim_session_client",
        Path("target/release/examples/sim_session_client"),
        Path("target/debug/examples/sim_session_client"),
    ]
    for cand in candidates:
        if cand.is_file():
            return cand.resolve()
    raise FileNotFoundError(
        "sim_session_client binary not found; build it with "
        "`cargo build --release --offline --locked -p dayz-bootstrap --example sim_session_client` "
        "or pass `--sim-client <path>`"
    )


def run_connected_session_case(args, sim_client: Path):
    """Drive real fail-closed loopback sessions (RSA/AES-CTR/HMAC + Steam + Stage 4/5 + ACKs)."""
    clients_n = args.connected_clients
    active_secs = max(3, min(args.seconds, 5))
    drain_ms = 2200
    synth_peers = min(args.peers, 16)
    with tempfile.TemporaryDirectory(prefix="dayz-connected-") as directory:
        root = Path(directory)
        extra_args = fixture(root, "livonia")
        build_loopback_steam_stub(root)
        game, query = port(socket.SOCK_DGRAM), port(socket.SOCK_DGRAM)
        while query == game:
            query = port(socket.SOCK_DGRAM)
        metrics = port(socket.SOCK_STREAM)
        cmd = [
            str(args.server.resolve()), "run", f"-port={game}", f"--query-port={query}",
            f"--metrics-port={metrics}", "--bind-ip=127.0.0.1", "--metrics-bind=127.0.0.1",
            "--steam-auth", f"--synthetic-peers={synth_peers}", "--verify-signatures=0",
            f"--duration-seconds={active_secs + 30}",
            *extra_args, str(root),
        ]
        with subprocess.Popen(cmd, cwd=root, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as proc:
            client_proc = None
            try:
                base = f"http://127.0.0.1:{metrics}"
                deadline = time.monotonic() + 20
                while True:
                    try:
                        with urlopen(base + "/healthz", timeout=2) as response:
                            assert json.load(response)["server_ready"]
                        break
                    except OSError:
                        if proc.poll() is not None:
                            _, err = proc.communicate(timeout=5)
                            raise RuntimeError(
                                f"connected-session server exited at startup with {proc.returncode}: {err}"
                            ) from None
                        if time.monotonic() >= deadline:
                            raise
                        time.sleep(0.05)

                client_cmd = [
                    str(sim_client),
                    f"--server=127.0.0.1:{game}",
                    f"--clients={clients_n}",
                    f"--seconds={active_secs}",
                    f"--drain-ms={drain_ms}",
                ]
                client_proc = subprocess.Popen(
                    client_cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True
                )

                # Observe nonzero connected players in live /metrics and /metrics.json while in-game.
                peak_players_online = 0
                observed_live_drain = False
                live_deadline = time.monotonic() + active_secs + (drain_ms / 1000.0) + 5.0
                active_end_est = time.monotonic() + active_secs
                while time.monotonic() < live_deadline:
                    with urlopen(base + "/metrics.json", timeout=2) as resp:
                        snap = json.load(resp)
                    peak_players_online = max(peak_players_online, int(snap["players_online"]))
                    if (
                        time.monotonic() >= active_end_est + 0.35
                        and snap["reliable_packets_acked"] > 0
                        and snap["reliable_unacked_inflight"] == 0
                    ):
                        observed_live_drain = True
                        break
                    if client_proc.poll() is not None:
                        break
                    time.sleep(0.15)

                # Gracefully stop the server while clients are still draining & ACKing so final
                # transfer telemetry captures steady drained state.
                proc.send_signal(signal.SIGTERM)
                logs, err_logs = proc.communicate(timeout=20)
                assert proc.returncode == 0, f"server rc={proc.returncode} stderr={err_logs} logs={logs}"

                client_out, client_err = client_proc.communicate(timeout=15)
                assert client_proc.returncode == 0, (
                    f"sim_session_client rc={client_proc.returncode} stderr={client_err} out={client_out}"
                )
            finally:
                if client_proc is not None and client_proc.poll() is None:
                    client_proc.kill()
                if proc.poll() is None:
                    proc.kill()

        client_report = json.loads(client_out)
        records = [json.loads(line) for line in logs.splitlines()]
        end = records[-1]
        assert end["mode"] == "dedicated_stopped" and end["ticks"] > 0, end
        tt = end["transfer_telemetry"]

        assert peak_players_online >= clients_n, f"expected >= {clients_n} live players, got {peak_players_online}"
        assert client_report["clients_in_game"] == clients_n, client_report
        assert client_report["replication_messages_decoded"] > 0, client_report
        assert client_report["decrypt_errors"] == 0, client_report
        assert client_report["checksum_errors"] == 0, client_report
        assert client_report["acks_sent"] > 0, client_report

        assert end["players_spawned"] >= clients_n, end
        assert tt["transport_timing_enabled"] is True, tt
        assert tt["replication_batches_dispatched"] > 0, tt
        assert tt["replication_reliable_packets_sent"] > 0, tt
        assert tt["replication_unreliable_packets_sent"] > 0, tt
        assert tt["replication_wire_bytes_sent"] > 0, tt
        assert tt["reliable_packets_acked"] > 0, tt
        assert observed_live_drain or tt["reliable_unacked_inflight"] == 0, (
            f"unacked queue never drained cleanly: {tt}"
        )
        assert tt["reliable_unacked_inflight"] <= clients_n * 2, (
            f"unexpected post-SIGTERM unacked backlog: {tt}"
        )
        assert tt["reliable_overflow_drops"] == 0, tt
        assert tt["reliable_retry_exhausted_drops"] == 0, tt
        assert tt["persistence_count"] > 0, tt

        persist_dir = Path(end["persistence_dir"])
        players_bin = persist_dir / "players.bin"
        world_bin = persist_dir / "world_objects.bin"
        assert players_bin.is_file() and players_bin.stat().st_size > 0, persist_dir
        assert world_bin.is_file() and world_bin.stat().st_size > 0, persist_dir

        print(json.dumps({
            "case": "connected_session_transfer",
            "clients_in_game": client_report["clients_in_game"],
            "peak_players_online": peak_players_online,
            "synthetic_peers": synth_peers,
            "ticks": end["ticks"],
            "p99_tick_us": end["p99_tick_us"],
            "max_tick_us": end["max_tick_us"],
            "replication_batches_dispatched": tt["replication_batches_dispatched"],
            "replication_reliable_packets_sent": tt["replication_reliable_packets_sent"],
            "replication_unreliable_packets_sent": tt["replication_unreliable_packets_sent"],
            "replication_wire_bytes_sent": tt["replication_wire_bytes_sent"],
            "client_replication_messages_decoded": client_report["replication_messages_decoded"],
            "reliable_packets_acked": tt["reliable_packets_acked"],
            "reliable_unacked_inflight": tt["reliable_unacked_inflight"],
            "observed_live_drain": observed_live_drain,
            "reliable_overflow_drops": tt["reliable_overflow_drops"],
            "reliable_retry_exhausted_drops": tt["reliable_retry_exhausted_drops"],
            "stage_us_totals": {
                "replication_tick_us_total": tt["replication_tick_us_total"],
                "replication_dispatch_us_total": tt["replication_dispatch_us_total"],
                "transport_encrypt_us_total": tt["transport_encrypt_us_total"],
                "transport_udp_send_us_total": tt["transport_udp_send_us_total"],
                "persistence_us_total": tt["persistence_us_total"],
            },
        }), flush=True)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without -O to enable assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--seconds", type=int, default=3, help="duration per map")
    parser.add_argument("--peers", type=int, default=12)
    parser.add_argument("--connected-clients", type=int, default=4,
                        help="simulated loopback clients for connected-session transfer case")
    parser.add_argument("--sim-client", type=Path, default=None,
                        help="path to sim_session_client example binary")
    parser.add_argument("--skip-connected", action="store_true",
                        help="skip the simulated connected-session transfer case")
    parser.add_argument("--require-connected", action="store_true",
                        help="fail if sim_session_client or cc is unavailable for the connected-session transfer case")
    args = parser.parse_args()
    if not 1 <= args.peers <= 120 or not 3 <= args.seconds <= 86370:
        parser.error("expected 1..120 peers and 3..86370 seconds")
    if not 1 <= args.connected_clients <= 32:
        parser.error("expected 1..32 connected clients")
    check_startup_rejections(args.server)
    run(args, "livonia", "enoch", [12800, 12800], signal.SIGTERM)
    run(args, "sakhalin", "sakhal", [15360, 15360], signal.SIGINT)
    run(args, "island", "island", [24000, 6000], None)
    run(args, "custom", "custom", [24000, 4096], None)
    if not args.skip_connected:
        cc_path = shutil.which("cc")
        sim_client = None
        sim_err = None
        try:
            sim_client = resolve_sim_client(args)
        except FileNotFoundError as exc:
            sim_err = exc
        if sim_client is not None and cc_path is not None:
            run_connected_session_case(args, sim_client)
        elif args.require_connected or args.sim_client is not None:
            if sim_err is not None:
                raise sim_err
            raise FileNotFoundError(
                "C compiler 'cc' not found (required for --require-connected loopback libsteam_api.so stub)"
            )
        else:
            reason = str(sim_err) if sim_err is not None else "C compiler 'cc' not found for loopback Steam stub"
            print(json.dumps({
                "case": "connected_session_transfer",
                "skipped": True,
                "reason": reason,
            }), flush=True)
