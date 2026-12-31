"""Validate an entire batch and keep an auditable set of per-round data."""
import csv
import json
import sys
from pathlib import Path
from statistics import median

from measure import PAIRS, REF


def check(ok, detail):
    if not ok:
        raise ValueError(detail)


def summarize(root):
    rows = []
    udp_samples = []
    udp = json.loads((root / "udp.json").read_text())
    check(udp["upstream"] == REF and len(udp["runs"]) == 4, "unexpected reference or pairs")
    for run, (client, server) in zip(udp["runs"], PAIRS):
        check((run["client"], run["server"]) == (client, server), "wrong peer")
        samples = run["samples"]
        check(len(samples) == 3, "missing round")
        for i, sample in enumerate(samples):
            for key, count in (("ping", 128), ("bulk", 1024)):
                data = sample[key]
                check(data["sent"] == data["received"] == data["echoed"] == count
                      and data["duplicates"] == 0, (client, server, i, key, data))
            ping, bulk = sample["ping"], sample["bulk"]
            udp_samples.append([client, server, i+1, ping["echoed"], bulk["echoed"],
                                ping["median_ms"], ping["p95_ms"], ping["p99_ms"], bulk["mbps"]])

        def med(key, field):
            return median(s[key][field] for s in samples)

        rows.append([client, server, 3456, med("ping", "median_ms"), med("ping", "p95_ms"),
                     med("ping", "p99_ms"), med("bulk", "mbps")])
    workloads = [
        ("streams", "loss", "262144", ("0", "1")),
        ("datagrams", "mode", "32768", ("inline", "packet")),
    ]
    if (root / "tokio.csv").exists() or (root / "tokio-udp.csv").exists():
        workloads.extend([("tokio", *workloads[0][1:]), ("tokio-udp", *workloads[1][1:])])
    for filename, axis, size, modes in workloads:
        with (root / (filename + ".csv")).open() as f:
            data = list(csv.DictReader(f))
        check(len(data) == 24, "partial trial set")
        for r in data:
            check(r["sent_bytes"] == r["echoed_bytes"] == size and r["streams"] == "4"
                  and r["up_drops"] == r["down_drops"] == ("2" if r.get("loss") == "1" else "0"),
                  r)
        for row in rows:
            for mode in modes:
                group = [r for r in data if [r["client"], r["server"]] == row[:2] and r[axis] == mode]
                check(sorted(r["run"] for r in group) == ["1", "2", "3"], group)
                row.append(median(float(r["echo_mbps"]) for r in group))
    if (root / "brief.csv").exists():
        with (root / "brief.csv").open() as f:
            data = list(csv.DictReader(f))
        check(len(data) == 12, "partial inline loss trial set")
        for row in rows:
            group = [r for r in data if [r["client"], r["server"]] == row[:2]]
            check(sorted(r["run"] for r in group) == ["1", "2", "3"], group)
            for r in group:
                count = int(r["echoes"])
                check(0 < count <= 64 and int(r["echoed_bytes"]) == count * 512
                      and r["up_drops"] == r["down_drops"] == "2" and r["sent_bytes"] == "32768"
                      and r["mode"] == "brief" and r["streams"] == "4", r)
                if r["client"] == "Rust":
                    check(int(r["rust_sources"]) > 0 and int(r["rust_groups"]) > 0, r)
            row.append(sum(int(r["echoes"]) for r in group))
        with (root / "serial.csv").open() as f:
            data = list(csv.DictReader(f))
        check(len(data) == 12, "partial serial inline loss trial set")
        for row in rows:
            group = [r for r in data if [r["client"], r["server"]] == row[:2]]
            check(sorted(r["run"] for r in group) == ["1", "2", "3"], group)
            for r in group:
                check(r["sent_bytes"] == r["echoed_bytes"] == "32768"
                      and r["up_drops"] == r["down_drops"] == "2"
                      and r["mode"] == "serial" and r["streams"] == "4", r)
            row.append(median(float(r["echo_mbps"]) for r in group))
    if (root / "mixed.csv").exists():
        with (root / "mixed.csv").open() as f:
            data = list(csv.DictReader(f))
        check(len(data) == 24, "partial mixed trial set")
        for row in rows:
            for loss in ("0", "1"):
                group = [r for r in data if [r["client"], r["server"]] == row[:2] and r["loss"] == loss]
                check(sorted(r["run"] for r in group) == ["1", "2", "3"], group)
                for r in group:
                    check(r["sent_bytes"] == r["echoed_bytes"] == "294912" and r["streams"] == "8"
                          and int(r["up_drops"]) == int(r["down_drops"]) == 2*int(loss)
                          and 0 < int(r["first_udp_us"]) <= int(r["udp_us"]) <= int(r["elapsed_us"])
                          and 0 < int(r["tcp_us"]) <= int(r["elapsed_us"])
                          and 0 < int(r["max_udp_us"]) < int(r["udp_us"]), r)
                for key in ("tcp_us", "first_udp_us", "max_udp_us"):
                    row.append(median(int(r[key]) for r in group) / 1000)
    if (root / "migration.csv").exists():
        with (root / "migration.csv").open() as f:
            migrations = list(csv.DictReader(f))
        check(len(migrations) == 24, "incomplete migration set")
        for row in rows:
            for level in ("0", "512"):
                subset = [r for r in migrations if [r["client"], r["server"]] == row[:2]
                          and r["drop_every"] == level]
                check(sorted(r["run"] for r in subset) == ["1", "2", "3"], subset)
                for item in subset:
                    check(item["echo_bytes"] == "8388608" and item["sids"] == item["ports"] == "3"
                          and item["flows"] == "16", item)
                    if "up2" in item:
                        check(min(int(item[d + str(i)]) for d in ("up", "down")
                                  for i in range(3)) >= 16, item)
                        for direction in ("up", "down"):
                            check(sum(int(item[direction + str(i)]) for i in range(3)) ==
                                  int(item[direction + "_large"]) - int(item[direction + "_drops"]), item)
                row.append(median(float(item["echo_mbps"]) for item in subset))
    if (root / "pressure.csv").exists():
        with (root / "pressure.csv").open() as f:
            pressure = list(csv.DictReader(f))
        check(len(pressure) == 36, "incomplete migration pressure set")
        for row in rows:
            for case, counter in [("late", "late"), ("cutover", "retired"), ("smaller", "mtu")]:
                subset = [r for r in pressure if [r["client"], r["server"]] == row[:2]
                          and r["case"] == case]
                check(sorted(r["run"] for r in subset) == ["1", "2", "3"], subset)
                for item in subset:
                    check(item["echo_bytes"] == "8388608" and item["sids"] == item["ports"] == "3"
                          and item["flows"] == "16" and float(item["max_read_gap_ms"]) > 0
                          and min(int(item["dropped_" + d]) for d in ("up", "down")) > 0
                          and sum(int(item[counter + "_" + d]) for d in ("up", "down")) > 0
                          and min(int(item[d + str(i)]) for d in ("up", "down")
                                  for i in range(3)) >= 16, item)
                row.append(median(float(item["echo_mbps"]) for item in subset))
    if (root / "lanes.csv").exists():
        with (root / "lanes.csv").open() as f:
            lanes = list(csv.DictReader(f))
        check(len(lanes) == 36, "incomplete multipath stream set")
        for row in rows:
            for scenario in ("clean", "skew", "cut"):
                subset = [r for r in lanes if [r["client"], r["server"]] == row[:2]
                          and r["case"] == scenario]
                check(sorted(r["run"] for r in subset) == ["1", "2", "3"], subset)
                for item in subset:
                    check(item["echo_bytes"] == "8388608" and item["sids"] == "1"
                          and item["ports"] == "2" and item["flows"] == "16", item)
                    if scenario == "cut":
                        check(min(int(item[v]) for v in ("after_up","after_down")) >= 512
                              and int(item["lost_up"])+int(item["lost_down"]) > 0, item)
                row.append(median(float(item["echo_mbps"]) for item in subset))
    for file, length in (("bursts.csv", "524288"), ("quick.csv", "16384")):
        if not (root / file).exists():
            continue
        with (root / file).open() as f:
            bursts = list(csv.DictReader(f))
        check(len(bursts) == 24, "incomplete request/reply measurements")
        for row in rows:
            for case in ("clean", "loss"):
                subset = [r for r in bursts if [r["client"], r["server"]] == row[:2] and r["case"] == case]
                check(sorted(r["run"] for r in subset) == ["1", "2", "3"], subset)
                for item in subset:
                    check(item["echo_bytes"] == length and item["lost_up"] == item["lost_down"]
                          == ("3" if case == "loss" else "0") and min(float(item[f"request_{i}_ms"])
                          for i in range(1, 17)) > 0, item)
                    if file == "quick.csv":
                        for direction in ("up", "down"):
                            check(sum(int(item[f"{direction}{i}"]) for i in range(2)) >= 16, item)
                        if row[0] == "Rust":
                            check(int(item["rust_copies"]) >= 0, item)
                    elif row[0] == "Rust":
                        check(0 < int(item["rust_samples"]) <= 16 and float(item["rust_rate_Bps"]) > 0, item)
                row.append(median(float(item["p50_ms"]) for item in subset))
                row.append(median(float(item["max_ms"]) for item in subset))
    if (root / "pause.csv").exists():
        with (root / "pause.csv").open() as f:
            data = list(csv.DictReader(f))
        check(len(data) == 12, "incomplete pause trials")
        for row in rows:
            group = [r for r in data if [r["client"], r["server"]] == row[:2]]
            check(sorted(r["run"] for r in group) == ["1", "2", "3"], group)
            for r in group:
                check(r["echo_bytes"] == "16384" and r["case"] == "pause"
                      and int(r["lost_down"]) > 0 and float(r["max_ms"]) >= 120, r)
            row.append(median(float(r["max_ms"]) for r in group))
    if (root / "rpc.csv").exists():
        with (root / "rpc.csv").open() as f:
            data = list(csv.DictReader(f))
        check(len(data) == 24, "incomplete concurrent short requests")
        for row in rows:
            for case in ("clean", "loss"):
                group = [r for r in data if [r["client"], r["server"]] == row[:2] and r["case"] == case]
                check(sorted(r["run"] for r in group) == ["1", "2", "3"], group)
                for r in group:
                    check(r["echo_bytes"] == "2113536" and 8 <= int(r["overlap"]) <= 16, r)
                    check(all((int(r[k]) > 0) == (case == "loss") for k in ("lost_up", "lost_down")), r)
                    times = [float(r[f"request_{i}_ms"]) for i in range(1, 17)]
                    check(min(times) > 0 and abs(median(times) - float(r["p50_ms"])) < .0001
                          and max(times) == float(r["max_ms"]), r)
                    if row[0] == "Rust":
                        check(0 < int(r["rust_beside"]) < int(r["rust_sources"]), r)
                row.extend(median(float(r[k]) for r in group) for k in ("p50_ms", "max_ms", "mbps"))
    if (root / "discovery.csv").exists():
        with (root / "discovery.csv").open() as f:
            discovery = list(csv.DictReader(f))
        check(len(discovery) == 8, "missing length discovery trial")
        for row in rows:
            for case in ("band", "combined"):
                result = [a for a in discovery if [a["client"], a["server"]] == row[:2]
                          and a["case"] == case]
                check(len(result) == 1, result)
                a = result[0]
                check(a["verified"] == "51" and a["verify_bytes"] == "65745"
                      and a["verify_drops"] == "0" and int(a["initial_drops"]) > 0
                      and min(int(a["padded_up"]), int(a["padded_down"])) >= 12
                      and int(a["max_down"]) == (1273 if case == "combined" else 1452), a)
                row.append(float(a["detect_s"]))
    if (root / "dense.csv").exists():
        with (root / "dense.csv").open() as f:
            dense = list(csv.DictReader(f))
        check(len(dense) == 4, "missing dense survey")
        for row in rows:
            matches = [a for a in dense if [a["client"], a["server"]] == row[:2]]
            check(len(matches) == 1 and matches[0]["case"] == "dense", matches)
            a = matches[0]
            if a["detect_s"]:
                check(a["verified"] == "51" and a["verify_drops"] == "0", a)
                row.append(float(a["detect_s"]))
            else:
                check(a["verified"] == "0", a)
                row.append("timeout")
    with (root / "udp.csv").open("w") as f:
        w = csv.writer(f, lineterminator="\n")
        w.writerow("client server run ping_echoes bulk_echoes p50_ms p95_ms p99_ms bulk_mbps".split())
        w.writerows(udp_samples)
    with (root / "summary.csv").open("w") as f:
        w = csv.writer(f, lineterminator="\n")
        columns = "client server udp_echoes p50_ms p95_ms p99_ms udp_mbps clean_mbps loss_mbps inline_mbps separate_mbps"
        if (root / "tokio.csv").exists():
            columns += " tokio_clean_mbps tokio_loss_mbps tokio_inline_mbps tokio_packet_mbps"
        if (root / "brief.csv").exists():
            columns += " brief_echoes_of_192 serial_mbps"
        if (root / "mixed.csv").exists():
            columns += " mixed_tcp_ms mixed_first_ms mixed_max_ms"
            columns += " mixed_loss_tcp_ms mixed_loss_first_ms mixed_loss_max_ms"
        if (root / "migration.csv").exists():
            columns += " migration_mbps migration_loss_mbps"
        if (root / "pressure.csv").exists():
            columns += " late_mbps cutover_mbps smaller_mbps"
        if (root / "lanes.csv").exists():
            columns += " dual_mbps dual_skew_mbps dual_cut_mbps"
        if (root / "bursts.csv").exists():
            columns += " burst_p50_ms burst_max_ms burst_loss_p50_ms burst_loss_max_ms"
        if (root / "quick.csv").exists():
            columns += " quick_p50_ms quick_max_ms quick_loss_p50_ms quick_loss_max_ms"
        if (root / "pause.csv").exists():
            columns += " pause_max_ms"
        if (root / "rpc.csv").exists():
            columns += " rpc_p50_ms rpc_max_ms rpc_mbps rpc_loss_p50_ms rpc_loss_max_ms rpc_loss_mbps"
        if (root / "discovery.csv").exists():
            columns += " band_s combined_s"
        if (root / "dense.csv").exists():
            columns += " dense_s"
        w.writerow(columns.split())
        w.writerows(rows)
    for row in rows:
        print(*row)


if __name__ == "__main__":
    summarize(Path(sys.argv[1]))
