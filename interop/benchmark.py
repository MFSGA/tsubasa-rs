"""Run comparable hybrid-mode binaries and export measurements and summaries."""
import argparse
import csv
import hashlib
import json
import platform
import statistics
import subprocess
from datetime import datetime, timezone
from pathlib import Path

from measure import PAIRS, REF, run

CASES = [
    ('hybrid', False, False, 1),
    ('cc', True, False, 1),
    ('fec', False, True, 1),
    ('combined', True, True, 1),
    ('combined', True, True, 2),
    ('combined', True, True, 4),
]


def command(*args):
    return subprocess.check_output(args, text=True).strip()


def export(dest, data):
    actual = [(c['mode'], c['cc'], c['fec'], c['paths']) for c in data['cases']]
    if actual != CASES or data['upstream'] != REF:
        raise ValueError("incomplete or unexpected benchmark suite")
    meta = {k: v for k, v in data.items() if k != 'cases'}
    (dest/'metadata.json').write_text(json.dumps(meta, indent=2)+'\n')
    rows, summary = [], []
    for case in data['cases']:
        if [(p['client'], p['server']) for p in case['pairs']] != PAIRS:
            raise ValueError("incomplete client/server matrix")
        reference = None
        for pair in case['pairs']:
            samples = pair['samples']
            if len(samples) != case['repeats']:
                raise ValueError("incomplete repetitions")
            totals = dict(sent=0, received=0, echoed=0, duplicates=0)
            base = dict(mode=case['mode'], paths=case['paths'], client=pair['client'], server=pair['server'])
            for i, sample in enumerate(samples, 1):
                row = dict(base, repetition=i)
                for phase in ('ping', 'bulk'):
                    rec = sample[phase]
                    for k in totals:
                        totals[k] += rec[k]
                    for k, v in rec.items():
                        if k != 'rtt_ns':
                            row[f'{phase}_{k}'] = v
                rows.append(row)
            rate = statistics.median(s['bulk']['mbps'] for s in samples)
            if (pair['client'], pair['server']) == ('Go', 'Go'):
                reference = rate
            summary.append(dict(base, **totals,
                                median_ms=statistics.median(s['ping']['median_ms'] for s in samples),
                                p95_ms=statistics.median(s['ping']['p95_ms'] for s in samples),
                                mbps=rate, relative_percent=round(100*(rate/reference-1), 1)))
    for name, records in [('rounds', rows), ('summary', summary)]:
        with (dest / f'{name}.csv').open('w', newline='') as f:
            writer = csv.DictWriter(f, fieldnames=records[0].keys(), lineterminator='\n')
            writer.writeheader()
            writer.writerows(records)
    for r in summary:
        print(r['mode'], r['paths'], r['client'], r['server'], r['echoed'], r['duplicates'],
              r['median_ms'], r['p95_ms'], r['mbps'], r['relative_percent'])
    return summary


def benchmark(dest):
    dest.mkdir(parents=True, exist_ok=True)
    executables = [Path('target') / folder / ('tsubasa-' + role)
                   for folder in ('', 'release') for role in ('client', 'server')]
    data = dict(started=datetime.now(timezone.utc).isoformat(), upstream=REF,
                rust_revision=command('git', 'log', '-1', '--format=%H', '--', 'src', 'Cargo.lock', 'Cargo.toml'),
                system=platform.system(), arch=platform.machine(), python=platform.python_version(),
                rustc=command('rustc', '--version'), go=command('go', 'version'),
                sha256={str(path): hashlib.sha256(path.read_bytes()).hexdigest() for path in executables},
                clock='monotonic_ns', cases=[])
    for mode, cc, fec, paths in CASES:
        args = argparse.Namespace(cc=cc, fec=fec, paths=paths, handshake='hybrid', repeats=3)
        case = dict(mode=mode, **vars(args), pairs=[])
        data['cases'].append(case)
        print('Measuring', mode, 'paths', paths, flush=True)
        for client, server in PAIRS:
            case['pairs'].append(run(client, server, args))
            (dest/'measurements.json').write_text(json.dumps(data, indent=2)+'\n')
    export(dest, data)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--output', type=Path, default=Path('target/comparison'))
    parser.add_argument('--summarize', action='store_true')
    args = parser.parse_args()
    if args.summarize:
        export(args.output, json.loads((args.output/'measurements.json').read_text()))
    else:
        benchmark(args.output)
