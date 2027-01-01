R=~/.local/share/cadpeek-runtime/ci-cache
F="$HOME/work/cadpeek-golden-bench/cases/4-1 施工总平面布置图a.dwg"
for c in "$@"; do
  B=$(ls -d $R/${c}*/target/ci/maiyulao-cad)
  rm -f target/hk/tr_$c.jsonl
  /usr/bin/time -f "$c total %e s rss %M KB" env CADPEEK_TRACE_JSONL=$PWD/target/hk/tr_$c.jsonl $B inspect "$F" --full --json > target/hk/out_$c.json
  python3 - "$c" <<PY
import json,sys
c=sys.argv[1]
rows=[json.loads(l) for l in open(f"target/hk/tr_{c}.jsonl")]
t0=rows[0]["ts_ms"]; m={}
for r in rows:
  n=r["node"]; d=r["data"]
  key=n if n!="trace.step" else "step:"+d.get("stage","")
  if n in("dwg.recover","inspect.extract") or n=="trace.step" or n=="titleblock.anchor": m.setdefault(key,r["ts_ms"]-t0)
print(c, m)
PY
done
