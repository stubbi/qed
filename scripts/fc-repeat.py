import os,runpy,json,hashlib,time,sys
from pathlib import Path
w=runpy.run_path("scripts/fc-writers.py")
root=Path(os.environ["REPLAY_ROOT"])
if sys.argv[1]=="make":
    root.mkdir()
    d=Path(sys.argv[2])
    index=json.loads((d/"index.json").read_text())
    assert index["image"]==w["IMAGE"]
    spec=next(x["fuzz"] for x in json.loads(Path("scripts/qualification/check-only/corpus/cases/04-parser.json").read_text())["cases"] if "fuzz" in x)
    bases=[]
    for n in spec["from"]:
        ref=index["cases"][n]
        b=(d/ref["file"]).read_bytes()
        assert hashlib.sha256(b).hexdigest()==ref["sha256"]
        bases.append(b)
    for i,m in enumerate(w["mutations"](bases,spec["seed"],spec["mutations"])):
        (root/f"{i}.delta").write_bytes(m)
else:
    frames=root/"frames"; frames.mkdir()
    outputs=root/"out"; outputs.mkdir()
    for i in range(2000):
        obj=json.loads((root/f"{i}.json").read_bytes())
        if obj["outcome"]=="refused": continue
        assert obj["outcome"]=="read"
        data=w["frame"](obj,(root/f"{i}.canon").read_bytes(),(root/f"{i}.delta").read_bytes())
        (frames/f"{i}.frame").write_bytes(data)
    w["run"](w["WRITE"],frames,outputs,Path(os.environ["QED_GATE_TABLE"]),time.monotonic()+1800)
    all_frames=list(frames.glob("*.frame"))
    counts={}
    for j,k in enumerate(w["KERNELS"]):
        misses=[p.name for p in all_frames if int((outputs/f"{p.name}.{j}.exit").read_text()) or (outputs/f"{p.name}.{j}").read_bytes()!=p.read_bytes()]
        counts[k]=dict(tried=2000,read=len(all_frames),reproduced=len(all_frames)-len(misses),misses=misses[:8])
    print("CANDIDATE_WRITERS",json.dumps(counts),flush=True)
    assert all(v["read"]==v["reproduced"] and v["read"]>0 for v in counts.values())
