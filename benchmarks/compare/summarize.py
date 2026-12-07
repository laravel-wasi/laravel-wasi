"""Print a Markdown comparison table from bench.py's measurements.csv."""

import csv
import statistics
import sys
from collections import defaultdict
from pathlib import Path


def main():
    path = Path(sys.argv[1])
    groups = defaultdict(list)
    servers, endpoints = [], []
    peak_rss = defaultdict(int)
    with path.open() as handle:
        for row in csv.DictReader(handle):
            server, endpoint = row["server"], row["endpoint"]
            if server not in servers:
                servers.append(server)
            if endpoint not in endpoints:
                endpoints.append(endpoint)
            groups[(server, endpoint)].append((float(row["rps"]), float(row["p50_ms"]), float(row["p99_ms"])))
            peak_rss[server] = max(peak_rss[server], int(row["peak_rss_kib"]))

    print("| Endpoint | " + " | ".join(servers) + " |")
    print("|---|" + "|".join(["---:"] * len(servers)) + "|")
    for endpoint in endpoints:
        cells = []
        for server in servers:
            samples = groups[(server, endpoint)]
            if not samples:
                cells.append("—")
                continue
            rps = statistics.median(s[0] for s in samples)
            p99 = statistics.median(s[2] for s in samples)
            cells.append(f"{rps:,.0f} ({p99:.2f} ms)")
        print(f"| {endpoint} | " + " | ".join(cells) + " |")

    print()
    print("Peak RSS: " + ", ".join(f"{s} {peak_rss[s] / 1024:.1f} MiB" for s in servers) + ".")


if __name__ == "__main__":
    main()
