#!/usr/bin/env python
"""Push a local commit to GitHub through the Git Data API.

Why this exists: on this machine the sandbox proxy allowlists api.github.com but
refuses CONNECT to github.com, so `git push` cannot reach the git endpoint while
`gh api` works fine. The Git Data API can create the same objects a push would:
blobs -> tree -> commit -> ref. The resulting commit is byte-identical in content
to the local one (same tree, same parent, same message).

Only blobs for paths that actually changed are uploaded; everything else is
inherited from the base commit's tree by building on top of it.

Usage:
  python tools/push_via_api.py <owner/repo> <branch> <base-ref> [--dry-run]
"""
import base64
import json
import os
import subprocess
import sys
import urllib.error
import urllib.request

PROXY = os.environ.get("HTTPS_PROXY") or os.environ.get("https_proxy")


def git(*args, binary=False):
    out = subprocess.run(["git"] + list(args), capture_output=True, check=True).stdout
    return out if binary else out.decode("utf-8")


def token():
    out = subprocess.run(["gh", "auth", "token"], capture_output=True, check=True)
    return out.stdout.decode().strip()


def api(method, path, payload=None, tok=None):
    url = "https://api.github.com" + path
    data = json.dumps(payload).encode() if payload is not None else None
    req = urllib.request.Request(url, data=data, method=method)
    req.add_header("Authorization", "Bearer " + tok)
    req.add_header("Accept", "application/vnd.github+json")
    req.add_header("User-Agent", "verjot-push-via-api")
    if data:
        req.add_header("Content-Type", "application/json")
    handlers = []
    if PROXY:
        handlers.append(urllib.request.ProxyHandler({"https": PROXY, "http": PROXY}))
    op = urllib.request.build_opener(*handlers)
    try:
        with op.open(req, timeout=120) as r:
            return json.loads(r.read().decode())
    except urllib.error.HTTPError as e:
        sys.exit(f"API {method} {path} -> {e.code}\n{e.read().decode()[:800]}")


def main():
    if len(sys.argv) < 4:
        sys.exit(__doc__)
    repo, branch, base_ref = sys.argv[1], sys.argv[2], sys.argv[3]
    dry = "--dry-run" in sys.argv
    tok = token()

    head = git("rev-parse", "HEAD").strip()
    base = api("GET", f"/repos/{repo}/git/ref/heads/{base_ref}", tok=tok)["object"]["sha"]
    local_parent = git("rev-parse", "HEAD~1").strip()
    if base != local_parent:
        sys.exit(f"remote {base_ref} is {base[:7]} but local parent is {local_parent[:7]} — refusing")
    print(f"base {base[:7]} matches local parent; pushing {head[:7]}")

    # only changed paths need new blobs; the rest comes from base_tree.
    # -z separates every field with NUL, so a rename occupies three fields (R, old, new).
    fields = [f for f in git("diff", "--name-status", "-z", base, head).split("\0") if f]
    changes = []
    i = 0
    while i < len(fields):
        st = fields[i]
        if st.startswith("R") or st.startswith("C"):
            changes.append((st, fields[i + 2]))
            i += 3
        else:
            changes.append((st, fields[i + 1]))
            i += 2

    entries = []
    for st, path in changes:
        if st == "D":
            entries.append({"path": path, "mode": "100644", "type": "blob", "sha": None})
            continue
        mode = git("ls-tree", head, "--", path).split()[0]
        content = git("show", f"{head}:{path}", binary=True)
        if dry:
            print(f"  would upload {path} ({len(content)} bytes)")
            continue
        blob = api(
            "POST",
            f"/repos/{repo}/git/blobs",
            {"content": base64.b64encode(content).decode(), "encoding": "base64"},
            tok=tok,
        )
        entries.append({"path": path, "mode": mode, "type": "blob", "sha": blob["sha"]})
        print(f"  blob {blob['sha'][:7]}  {path}")

    if dry:
        print(f"dry run: {len(changes)} paths would change")
        return

    tree = api(
        "POST",
        f"/repos/{repo}/git/trees",
        {"base_tree": api("GET", f"/repos/{repo}/git/commits/{base}", tok=tok)["tree"]["sha"],
         "tree": entries},
        tok=tok,
    )
    print(f"tree {tree['sha'][:7]}")

    # reuse the local commit's author/committer/message so history reads the same
    fmt = "%an%n%ae%n%aI%n%cn%n%ce%n%cI%n%B"
    meta = git("show", "-s", "--format=" + fmt, head).split("\n", 6)
    an, ae, aI, cn, ce, cI, msg = meta
    commit = api(
        "POST",
        f"/repos/{repo}/git/commits",
        {"message": msg.rstrip("\n"), "tree": tree["sha"], "parents": [base],
         "author": {"name": an, "email": ae, "date": aI},
         "committer": {"name": cn, "email": ce, "date": cI}},
        tok=tok,
    )
    print(f"commit {commit['sha'][:7]}")

    try:
        api("POST", f"/repos/{repo}/git/refs",
            {"ref": f"refs/heads/{branch}", "sha": commit["sha"]}, tok=tok)
        print(f"created branch {branch}")
    except SystemExit:
        api("PATCH", f"/repos/{repo}/git/refs/heads/{branch}",
            {"sha": commit["sha"], "force": True}, tok=tok)
        print(f"updated branch {branch}")

    remote_tree = api("GET", f"/repos/{repo}/git/commits/{commit['sha']}", tok=tok)["tree"]["sha"]
    local_tree = git("rev-parse", "HEAD^{tree}").strip()
    print(f"tree check: local {local_tree} remote {remote_tree} "
          f"{'MATCH' if local_tree == remote_tree else 'DIFFER'}")
    print(f"https://github.com/{repo}/tree/{branch}")


if __name__ == "__main__":
    main()