"""Run isolated Linux server processes with synthetic, temporary mission data."""

import argparse
import json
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


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without -O to enable assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--seconds", type=int, default=3, help="duration per map")
    parser.add_argument("--peers", type=int, default=12)
    args = parser.parse_args()
    if not 1 <= args.peers <= 120 or not 3 <= args.seconds <= 86370:
        parser.error("expected 1..120 peers and 3..86370 seconds")
    check_startup_rejections(args.server)
    run(args, "livonia", "enoch", [12800, 12800], signal.SIGTERM)
    run(args, "sakhalin", "sakhal", [15360, 15360], signal.SIGINT)
    run(args, "island", "island", [24000, 6000], None)
    run(args, "custom", "custom", [24000, 4096], None)
