import json

rows = [json.loads(l) for l in open(r".baka-debug\smoke\report.jsonl", encoding="utf-8")]
real = [r for r in rows if isinstance(r.get("bytes"), int)]
print("实测下载条目", len(real), "总流量 MB", round(sum(r["bytes"] for r in real) / 1e6))
for limit in (1e6, 3e6, 6e6, 10e6):
    print(f"< {limit/1e6:.0f} MB:", sum(1 for r in real if r["bytes"] < limit))
small = sorted((r for r in real if r["bytes"] < 6e6), key=lambda r: r["bytes"])
for r in small:
    print(f"  {r['bytes']/1e6:5.2f}MB {r['id']:26s} {r['status']:11s} "
          f"exe={str(r.get('runtime')):8s} title={str(r.get('title'))[:20]}")
print("\n-- 未打包 exe（需注入运行时）--")
for r in real:
    if r.get("runtime") not in ("bundled",):
        print(f"  {r['id']:26s} {r['status']:11s} {r.get('runtime')} {r.get('root_files')}")
print("\n-- 大包 --")
for r in sorted(real, key=lambda r: -r["bytes"])[:8]:
    print(f"  {r['bytes']/1e6:7.1f}MB {r['id']:26s} {r['status']:11s} {str(r.get('title'))[:24]}")
print("\n-- 硬故障 --")
for r in rows:
    if r["status"] in ("no_erb", "unzip_fail", "error_dialog", "download_fail", "launch_fail",
                       "error_after_input", "skipped_large"):
        print(f"  {r['status']:14s} {r['id']:26s} {str(r.get('detail') or r.get('dialog') or '')[:90]}")
