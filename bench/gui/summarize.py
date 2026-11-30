"""Writes a Markdown table (median of runs per toolkit/renderer) from out/results.jsonl and out/failures.jsonl."""
import json
import statistics
import sys
from pathlib import Path

out = Path(sys.argv[1] if len(sys.argv) > 1 else "out")
results = [json.loads(l) for l in (out / "results.jsonl").read_text().splitlines() if l.strip()]
failures = [json.loads(l) for l in (out / "failures.jsonl").read_text().splitlines() if l.strip()]

columns = [
    ("startup ms", lambda r: r["startup_ms"]),
    ("main to 1st frame ms", lambda r: r["main_to_first_frame_ms"]),
    ("stream wall ms", lambda r: r["stream"]["wall_ms"]),
    ("stream frames", lambda r: r["stream"]["frames"]),
    ("stream frame interval mean ms", lambda r: r["stream"]["interval_mean_ms"]),
    ("stream frame interval p95 ms", lambda r: r["stream"]["interval_p95_ms"]),
    ("stream busy/frame mean ms", lambda r: r["stream"]["busy_mean_ms"]),
    ("stream busy/frame p95 ms", lambda r: r["stream"]["busy_p95_ms"]),
    ("stream CPU ms", lambda r: r["stream"]["cpu_ms"]),
    ("list wall ms", lambda r: r["list"]["wall_ms"]),
    ("list frames", lambda r: r["list"]["frames"]),
    ("list frame interval mean ms", lambda r: r["list"]["interval_mean_ms"]),
    ("list frame interval p95 ms", lambda r: r["list"]["interval_p95_ms"]),
    ("list busy/frame mean ms", lambda r: r["list"]["busy_mean_ms"]),
    ("list busy/frame p95 ms", lambda r: r["list"]["busy_p95_ms"]),
    ("list CPU ms", lambda r: r["list"]["cpu_ms"]),
    ("idle frames (5 s)", lambda r: r["idle"]["frames"]),
    ("idle CPU ms (5 s)", lambda r: r["idle"]["cpu_ms"]),
    ("peak RSS MB", lambda r: r["peak_rss_mb"]),
    ("final RSS MB", lambda r: r["final_rss_mb"]),
]

groups = {}
for r in results:
    groups.setdefault((r["os"], r["toolkit"], r["toolkit_version"], r["renderer"]), []).append(r)

lines = ["## GUI benchmark (median of runs)", ""]
keys = sorted(groups)
lines.append("| metric | " + " | ".join(f"{k[2]} / {k[3]} ({k[0]}, n={len(groups[k])})" for k in keys) + " |")
lines.append("|---|" + "---|" * len(keys))
for name, get in columns:
    cells = []
    for k in keys:
        v = statistics.median(get(r) for r in groups[k])
        cells.append(f"{v:.1f}" if isinstance(v, float) else str(v))
    lines.append(f"| {name} | " + " | ".join(cells) + " |")

lines += ["", "### Renderer that actually drew", ""]
for k in keys:
    details = sorted({r.get("renderer_detail", "") for r in groups[k]})
    lines.append(f"- {k[2]} / {k[3]} ({k[0]}): " + "; ".join(f"`{d}`" for d in details))

if failures:
    lines += ["", "### Renderers that did not run", ""]
    for f in failures:
        tail = f["stderr_tail"].strip().splitlines()[-3:] if f["stderr_tail"].strip() else ["(no stderr)"]
        lines.append(f"- {f['bench']} / {f['renderer']} run {f['run']}: exit {f['exit_code']}: `{' / '.join(tail)[:400]}`")

print("\n".join(lines))
