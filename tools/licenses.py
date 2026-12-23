# Writes the licences of everything built into the program:  python tools/licenses.py THIRD-PARTY-LICENSES.txt
import json, pathlib, subprocess, sys

root = pathlib.Path(__file__).resolve().parent.parent
meta = json.loads(subprocess.run(["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", "x86_64-pc-windows-msvc"], cwd=root, capture_output=True, check=True).stdout)
packages, nodes = {p["id"]: p for p in meta["packages"]}, {n["id"]: n for n in meta["resolve"]["nodes"]}
seen, todo = set(), [meta["resolve"]["root"]]
while todo:  # what's linked in, not what only builds or tests it
    if (i := todo.pop()) not in seen:
        seen.add(i)
        todo += [d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
seen.remove(meta["resolve"]["root"])

texts, bare = {}, []
for p in sorted((packages[i] for i in seen), key=lambda p: p["name"]):
    name = f'{p["name"]} {p["version"]} ({p["license"]})'
    files = [f for f in pathlib.Path(p["manifest_path"]).parent.rglob("*") if f.is_file() and any(w in f.name.upper() for w in ("LICENSE", "LICENCE", "COPYING", "NOTICE", "OFL", "UFL")) and f.suffix.lower() in ("", ".txt", ".md")]
    for f in files:
        texts.setdefault(f.read_text("utf-8", "replace").strip(), []).append(name)
    if not files:
        bare.append(f'{name}  {p["repository"] or ""}')
out = ["Danvinci Dissolve contains the following software.", (root / "assets/noise-removal.LICENSE.txt").read_text("utf-8").strip()]
out += ["\n".join(sorted(set(names))) + "\n\n" + text for text, names in texts.items()]
out.append("These come without a licence file of their own. Those offered under the Apache License 2.0 are used under it (its text is above):\n\n" + "\n".join(bare))
pathlib.Path(sys.argv[1]).write_text(("\n\n" + "=" * 100 + "\n\n").join(out) + "\n", "utf-8")
print(len(seen), "packages;", len(bare), "without a text:", *bare, sep="\n  ")
