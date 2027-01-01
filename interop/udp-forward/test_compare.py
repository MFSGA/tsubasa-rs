"""Local tests for pairing and metric units. Run with Python's unittest runner."""
import argparse
import csv
import io
import json
import tempfile
import unittest
from collections import Counter
from contextlib import contextmanager, redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

from compare import BURSTS, CASES, FIELDS, PAIRS, endpoint, main, order, udp_counters
from summarize import summarize


class Comparison(unittest.TestCase):
    def test_balanced_cycle(self):
        cycle = [list(order(i)) for i in range(8)]
        for position in zip(*cycle):
            self.assertCountEqual(position, PAIRS)
        follows = Counter((a, b) for row in cycle for a, b in zip(row, row[1:]))
        self.assertEqual(follows, {(a, b): 1 for a in PAIRS for b in PAIRS if a != b})

    def test_identical_executables_warn_but_allow_control(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            original, alias = root / "a", root / "b"
            original.touch()
            alias.symlink_to(original)
            output = root / "report.csv"
            argv = ["compare.py", str(output), "--baseline", str(original), "--candidate", str(alias),
                    "--rounds", "1", "--case", "small"]
            with patch("sys.argv", argv), patch.object(Path, "is_file", return_value=True), \
                    patch("os.access", return_value=True), patch("compare.trial") as trial, \
                    redirect_stderr(io.StringIO()) as error, \
                    redirect_stdout(io.StringIO()):
                self.assertEqual(main(), 0)
            self.assertIn("same server executable", error.getvalue())
            self.assertEqual(trial.call_count, len(PAIRS))

    def test_failed_trial_is_preserved_and_does_not_skip_other_pairs(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            original, candidate = root / "a", root / "b"
            original.touch()
            candidate.touch()
            output = root / "report.csv"
            argv = ["compare.py", str(output), "--baseline", str(original), "--candidate", str(candidate),
                    "--rounds", "1", "--case", "small", "--chimera-stats"]
            with patch("sys.argv", argv), patch.object(Path, "is_file", return_value=True), \
                    patch("os.access", return_value=True), redirect_stderr(io.StringIO()), \
                    redirect_stdout(io.StringIO()), patch("compare.trial", side_effect=[
                        TimeoutError("warmup"), *([None] * (len(PAIRS) - 1))
                    ]) as trial:
                self.assertEqual(main(), 1)
                with output.open(newline="") as f:
                    rows = list(csv.DictReader(f))
                self.assertEqual(rows[0]["error"], "TimeoutError before READY")
                self.assertEqual([(r["client"], r["server"]) for r in rows], list(order(0)))
                self.assertTrue(all(r["chimera_stats"] == "1" for r in rows))
                self.assertTrue(all(not r["error"] for r in rows[1:]))
                with self.assertRaisesRegex(ValueError, "failed or incomplete"):
                    list(summarize(output, ["small"], 1))
                snapshot = output.read_bytes()
                with self.assertRaises(FileExistsError):
                    main()
                self.assertEqual(output.read_bytes(), snapshot)
                self.assertEqual(trial.call_count, len(PAIRS))

    def test_load_cases(self):
        self.assertTrue(BURSTS <= CASES.keys())
        for name, (sessions, flows, sizes, period) in CASES.items():
            if name in BURSTS:
                self.assertEqual(period, 0)
                self.assertEqual(16 % len(sizes), 0)
                self.assertEqual(65536 % (flows * 16), 0)
            self.assertTrue(0 < sessions <= 128 and 0 < flows <= 1024)
            self.assertEqual(flows % sessions, 0)
            self.assertLessEqual(flows // sessions, 256)
            self.assertEqual(65536 % flows, 0)
            self.assertTrue(0 <= period <= 1_000_000)
            self.assertTrue(1 <= len(sizes) <= 4 and all(8 <= size <= 1200 for size in sizes))
            for n in (65536, 524288):
                self.assertEqual(n % (flows * len(sizes)), 0)

    def test_udp_socket_ownership(self):
        with tempfile.TemporaryDirectory() as directory:
            proc = Path(directory)
            fd, net = proc / "77/fd", proc / "77/net"
            fd.mkdir(parents=True)
            net.mkdir()
            (fd / "3").symlink_to("socket:[123]")
            (fd / "4").symlink_to("socket:[123]")
            (fd / "8").symlink_to("socket:[789]")
            (fd / "9").symlink_to("pipe:[456]")
            (net / "udp").write_text("header\n0 a b c d e f g h 123 i j 7\n1 a b c d e f g h 456 i j 9\n")
            self.assertEqual(udp_counters(77, proc), (1, 7))
            (net / "udp6").write_text("header\n0 a b c d e f g h 789 i j 5\n")
            self.assertEqual(udp_counters(77, proc), (2, 12))

    def test_paced_cases(self):
        rate = {}
        for name, (_, flows, sizes, period) in CASES.items():
            if period:
                rate[name] = round(8 * flows * sum(sizes) / len(sizes) / period, 2)
        self.assertEqual(rate, {"paced": 100.82, "paced-peak": 51.2})

    def test_detailed_counters_are_opt_in(self):
        @contextmanager
        def inspect(kind, role, work, *args):
            yield json.loads((work / "config.json").read_text())

        args = argparse.Namespace(chimera_server=Path("unused"), server_cpus=None)
        documents = []
        for flag in (False, True):
            args.chimera_stats = flag
            with tempfile.TemporaryDirectory() as root, patch("endpoint_matrix.running", inspect):
                with endpoint("Chimera", "server", Path(root), 8081, 8082, 0, "fixture", args) as settings:
                    documents.append(settings)
        policy = documents[1].pop("policy")
        self.assertEqual(documents[0], documents[1])
        self.assertTrue(policy["levels"]["0"]["statsUserUplink"])
        self.assertTrue(policy["system"]["statsInboundUplink"])
        self.assertTrue(policy["system"]["statsOutboundDownlink"])

    def test_summary(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "fixture.csv"

            def run(rows, case="small"):
                with path.open("w", newline="") as f:
                    writer = csv.DictWriter(f, FIELDS)
                    writer.writeheader()
                    writer.writerows(rows)
                return list(summarize(path, [case], 1))

            rows = [dict(case="small", round=1, client=c, server=s, chimera_stats=0, count=65536, open_burst=128,
                         warmup_limit_s=45, warmup_ms=100,
                         elapsed_ns=1_000_000_000, server_cpu_ms=1020, server_cpu_ns=1_024_000_000, client_cpu_ms=2048,
                         client_peak_mib=8, client_rss_mib=7, server_peak_mib=8, server_rss_mib=6,
                         p50_ns=500, p95_ns=1000, p99_ns=2000, p999_ns=3000, max_ns=4000, tail_mean_ns=2750)
                    for c, s in PAIRS]
            self.assertEqual(run(rows)[0][4:], (67.109, 15.625, 102.4, 0.5, 1, 2, 3, 2.75, 100, 7, 6, 0, "", "", ""))
            measured = [r | dict(client_udp_sockets=8, client_udp_drops=1, server_udp_sockets=129,
                                 server_udp_drops=0, echo_udp_sockets=1, echo_udp_drops=2) for r in rows]
            self.assertEqual(run(measured)[0][-3:], (1, 0, 2))
            for change in ({"client_udp_drops": -1}, {"echo_udp_sockets": 0}, {"server_udp_drops": ""}):
                with self.assertRaises(ValueError):
                    run([*measured[:-1], measured[-1] | change])
            with self.assertRaises(ValueError):
                run([*measured[:-1], rows[-1]])
            varied = [r | {"case": "varied"} for r in rows]
            self.assertEqual(run(varied, "varied")[0][4], 249.561)
            for invalid in (rows[:-1], rows + rows[:1], [*rows[:-1], rows[-1] | {"error": "timeout"}],
                            [*rows[:-1], rows[-1] | {"server_rss_mib": "nan"}],
                            [*rows[:-1], rows[-1] | {"client_cpu_ms": -1}],
                            [*rows[:-1], rows[-1] | {"elapsed_ns": 3999}],
                            [*rows[:-1], rows[-1] | {"server_cpu_ns": 0}],
                            [*rows[:-1], rows[-1] | {"count": 524288}],
                            [*rows[:-1], rows[-1] | {"chimera_stats": 1}],
                            [r | {"chimera_stats": 2} for r in rows],
                            [*rows[:-1], rows[-1] | {"open_burst": 64}],
                            [*rows[:-1], rows[-1] | {"warmup_ms": "inf"}],
                            [*rows[:-1], rows[-1] | {"warmup_limit_s": 0}],
                            [*rows[:-1], rows[-1] | {"warmup_limit_s": 2}],
                            [*rows[:-1], rows[-1] | {"tail_mean_ns": 1999}],
                            [*rows[:-1], rows[-1] | {"tail_mean_ns": 4001}],
                            [*rows[:-1], rows[-1] | {"p99_ns": 4000}]):
                with self.assertRaises(ValueError):
                    run(invalid)


if __name__ == "__main__":
    unittest.main()
