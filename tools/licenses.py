#!/usr/bin/env python3
"""The licenses of everything inside the microbbs program."""
import json
import pathlib
import subprocess

tree = subprocess.run(
    ["cargo", "tree", "--locked", "-e", "normal", "--target", "aarch64-unknown-linux-musl", "--prefix", "none", "-f", "{p}"],
    check=True, capture_output=True, text=True,
).stdout
used = {tuple(line.split()[:2]) for line in tree.splitlines() if line}
meta = json.loads(subprocess.run(["cargo", "metadata", "--locked", "--format-version", "1"], check=True, capture_output=True, text=True).stdout)
print("MicroBBS is free software under the AGPL 3.0: https://github.com/meshbbs/meshbbs-micro")
print("The program also contains the software below, and SQLite, which is in the public domain.")
for p in sorted(meta["packages"], key=lambda p: p["name"]):
    if p["source"] is None or (p["name"], "v" + p["version"]) not in used:
        continue
    print(f"\n\n======== {p['name']} {p['version']}: {p['license']} ========")
    print(p["repository"] or "")
    files = sorted(f for f in pathlib.Path(p["manifest_path"]).parent.iterdir() if f.name.upper().startswith(("LICENSE", "COPYING", "NOTICE")))
    # With a choice of licenses the MIT text is the short one
    for f in [f for f in files if "MIT" in f.name.upper()] or files:
        print("\n" + f.read_text(errors="replace").strip())
print("\n\n======== The Rust standard library: MIT OR Apache-2.0 ========\nhttps://github.com/rust-lang/rust")
print("\n\n======== musl: MIT ========\nhttps://musl.libc.org, Copyright 2005-2020 Rich Felker, et al.")
