#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Sign a new official package revision or verify the Git-backed registry without private keys."""
import argparse
import base64
import hashlib
import json
import os
import re
import stat
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
REGISTRY = ROOT / "registry"
PLUGINS = {
    "@vapor/bonsai-namer": ("bonsai-namer.ts", ["name_task", "session.row.leading_visual"], ["session-art"], ["session-art"], ["llm.local"]),
    "@vapor/forum": ("forum-plugin.ts", ["workspace.pages"], [], [], []),
}

def json_bytes(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf-8")

def document(raw):
    def unique(rows):
        result = dict(rows)
        if len(result) != len(rows):
            raise ValueError("duplicate package field")
        return result
    return json.loads(raw, object_pairs_hook=unique)


def fields(obj, expected):
    if type(obj) is not dict or set(obj) != set(expected.split()):
        raise ValueError("unexpected package fields")


def authored_package(root, identifier, version):
    """Read the declared source without walking any runtime storage folders."""
    if not re.fullmatch(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)", version):
        raise ValueError("expected stable version")
    filename, slots, reads, writes, ml = PLUGINS[identifier]
    directory = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fd = os.open(filename, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
        with os.fdopen(fd, "rb") as source:
            info = os.fstat(fd)
            if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or not 0 < info.st_size <= 512 * 1024:
                raise ValueError("expected a bounded regular source file without links")
            raw = source.read(info.st_size + 1)
            after = os.fstat(fd)
            if len(raw) != info.st_size or info.st_ctime_ns != after.st_ctime_ns or info.st_mtime_ns != after.st_mtime_ns:
                raise ValueError("source changed during review")
    finally:
        os.close(directory)
    return {"id":identifier, "version":version,
            "permissions":{"storage":False,"facets_read":reads,"facets_write":writes,"ml":ml,"network":[],"ui_slots":slots},
            "source":raw.decode("utf-8")}


def review(bundle):
    return {"id":bundle["id"], "version":bundle["version"],
            "source_file":PLUGINS[bundle["id"]][0], "source_bytes":len(bundle["source"].encode()),
            "permissions":bundle["permissions"], "payload_sha256":hashlib.sha256(message(bundle)).hexdigest()}


def message(bundle):
    fields(bundle, "id version permissions source" + (" signature" if "signature" in bundle else ""))
    p = bundle["permissions"]
    fields(p, "storage facets_read facets_write ml network ui_slots")
    if type(p["storage"]) is not bool or any(type(values) is not list or any(type(x) is not str for x in values)
        for name, values in p.items() if name != "storage"):
        raise ValueError("invalid package permissions")
    if not all(type(bundle[k]) is str for k in ("id", "version", "source")):
        raise ValueError("invalid package fields")
    ordered = {k: p[k] for k in ("storage", "facets_read", "facets_write", "ml", "network", "ui_slots")}
    return json_bytes(["vapor-vpkg-v1", bundle["id"], bundle["version"], ordered, bundle["source"]])

def openssl(*args):
    return subprocess.run(["openssl", *map(str,args)], check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE).stdout

def validate_index(registry, key):
    index = document((registry / "index.json").read_bytes())
    fields(index, "schema packages")
    if type(index["schema"]) is not int or index["schema"] != 1 or type(index["packages"]) is not list: raise ValueError("unsupported index")
    seen = set()
    with tempfile.TemporaryDirectory() as tmp:
        workspace = Path(tmp)
        pub = workspace / "publisher.der"
        pub.write_bytes(bytes.fromhex("302a300506032b6570032100" + key))
        for entry in index["packages"]:
            fields(entry, "id version publisher sha256 bytes")
            identity = (entry["id"],entry["version"])
            if identity in seen or identity[0] not in PLUGINS or not re.fullmatch(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)", identity[1]):
                raise ValueError("invalid or duplicate package identity")
            seen.add(identity)
            digest = entry["sha256"]
            if not re.fullmatch(r"[0-9a-f]{64}",digest): raise ValueError("invalid digest")
            raw = (registry / "blobs" / (digest + ".vpkg")).read_bytes()
            if not (0 < len(raw) == entry["bytes"] <= 512 * 1024) or hashlib.sha256(raw).hexdigest() != digest or entry["publisher"] != key:
                raise ValueError("package digest, size or publisher mismatch")
            bundle = document(raw)
            fields(bundle, "id version permissions source signature")
            if (bundle["id"],bundle["version"]) != identity: raise ValueError("bundle identity mismatch")
            (workspace / "signed").write_bytes(message(bundle))
            (workspace / "signature").write_bytes(bytes.fromhex(bundle["signature"]))
            openssl("pkeyutl", "-verify", "-pubin", "-keyform", "DER", "-inkey", pub,
                    "-rawin", "-in", workspace/"signed", "-sigfile", workspace/"signature")
        if {p[0] for p in seen} != set(PLUGINS): raise ValueError("missing first-party plugin")

def detached_signatures(registry, key, signing_key, verifier):
    public_file = registry / "publisher.minisign.pub"
    public_packet = base64.b64decode(public_file.read_text().splitlines()[1], validate=True)
    if len(public_packet) != 42 or public_packet[:2] != b"Ed" or public_packet[10:] != bytes.fromhex(key):
        raise ValueError("minisign key differs from the pinned package publisher")
    key_id = public_packet[2:10]
    with tempfile.TemporaryDirectory() as tmp:
        message_file = Path(tmp) / "message"
        signature_file = Path(tmp) / "signature"
        pub = Path(tmp) / "publisher.der"
        pub.write_bytes(bytes.fromhex("302a300506032b6570032100" + key))

        def sign(payload):
            message_file.write_bytes(payload)
            return openssl("pkeyutl", "-sign", "-inkey", signing_key, "-rawin", "-in", message_file)

        def verify(payload, signature):
            message_file.write_bytes(payload)
            signature_file.write_bytes(signature)
            openssl("pkeyutl", "-verify", "-pubin", "-keyform", "DER", "-inkey", pub,
                    "-rawin", "-in", message_file, "-sigfile", signature_file)

        for entry in json.loads((registry / "index.json").read_text())["packages"]:
            package = registry / "blobs" / (entry["sha256"] + ".vpkg")
            sidecar = package.with_suffix(".vpkg.minisig")
            prehash = hashlib.blake2b(package.read_bytes(), digest_size=64).digest()
            comment = f"file:{package.name} package:{entry['id']} version:{entry['version']}"
            if signing_key and not sidecar.exists():
                signature = sign(prehash)
                packet = b"ED" + key_id + signature
                global_signature = sign(signature + comment.encode())
                sidecar.write_text("untrusted comment: Vapor official package signature\n"
                                   + base64.b64encode(packet).decode() + "\ntrusted comment: "
                                   + comment + "\n" + base64.b64encode(global_signature).decode() + "\n")
            lines = sidecar.read_text().splitlines()
            if len(lines) != 4 or not lines[0].startswith("untrusted comment: ") or lines[2] != "trusted comment: " + comment:
                raise ValueError("invalid minisign comments")
            packet = base64.b64decode(lines[1], validate=True)
            if len(packet) != 74 or packet[:10] != b"ED" + key_id:
                raise ValueError("invalid minisign signature packet")
            verify(prehash, packet[10:])
            verify(packet[10:] + comment.encode(), base64.b64decode(lines[3], validate=True))
            if verifier:
                subprocess.run([str(verifier), "-V", "-H", "-q", "-p", public_file, "-m", package],
                               check=True)

def sign_registry(registry, key, version, signing_key, source_dir, selected, reviewed=None):
    inputs = [authored_package(source_dir, name, version) for name in PLUGINS if not selected or name == selected]
    if reviewed and (len(inputs) != 1 or review(inputs[0])["payload_sha256"] != reviewed):
        raise ValueError("the selected package differs from the reviewed payload")
    pub = openssl("pkey", "-in", signing_key, "-pubout", "-outform", "DER")
    if pub != bytes.fromhex("302a300506032b6570032100" + key): raise ValueError("signer differs from pinned publisher")
    index_path = registry / "index.json"
    index = document(index_path.read_bytes()) if index_path.exists() else {"schema":1,"packages":[]}
    with tempfile.TemporaryDirectory() as tmp:
        for bundle in inputs:
            identifier = bundle["id"]
            msg = Path(tmp)/"signed"
            msg.write_bytes(message(bundle))
            bundle["signature"] = openssl("pkeyutl","-sign","-inkey",signing_key,"-rawin","-in",msg).hex()
            raw=json_bytes(bundle); digest=hashlib.sha256(raw).hexdigest()
            if len(raw) > 512 * 1024: raise ValueError("package too large")
            entry={"id":identifier,"version":version,"publisher":key,"sha256":digest,"bytes":len(raw)}
            prior=next((item for item in index["packages"] if (item["id"],item["version"])==(identifier,version)),None)
            if prior and prior != entry: raise ValueError("published revision is immutable")
            path=registry/"blobs"/(digest+".vpkg")
            if path.exists() and path.read_bytes()!=raw: raise ValueError("digest collision")
            if not path.exists(): path.write_bytes(raw)
            if not prior: index["packages"].append(entry)
        index["packages"].sort(key=lambda e:(e["id"], tuple(map(int,e["version"].split(".")))))
        index_path.write_text(json.dumps(index,indent=2)+"\n")

if __name__ == "__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    actions=parser.add_mutually_exclusive_group()
    actions.add_argument("--sign", metavar="PRIVATE_KEY", type=Path)
    actions.add_argument("--preview", action="store_true", help="Show the authored inputs and permissions without signing")
    parser.add_argument("--reviewed-sha256", help="Require an exact payload match when signing one package")
    parser.add_argument("--minisign", help="Also run the standard minisign verifier on every detached signature")
    parser.add_argument("--version")
    parser.add_argument("--package", choices=sorted(PLUGINS))
    parser.add_argument("--source-dir", type=Path, default=ROOT/"crates/vapor-app-core/plugins")
    parser.add_argument("--previous", type=Path, help="Previously reviewed index for immutability checks")
    args=parser.parse_args()
    if args.reviewed_sha256 is not None and not (args.sign and args.package and re.fullmatch("[0-9a-f]{64}",args.reviewed_sha256)):
        parser.error("--reviewed-sha256 requires one digest, --sign, and --package")
    if args.preview:
        if not (args.package and args.version):
            parser.error("--preview requires --package and --version")
        print(json.dumps(review(authored_package(args.source_dir,args.package,args.version)),indent=2))
        raise SystemExit(0)
    key=(REGISTRY/"publisher.pub").read_text().strip()
    if args.sign:
        if not args.version: parser.error("--sign requires --version")
        sign_registry(REGISTRY,key,args.version,args.sign,args.source_dir,args.package,args.reviewed_sha256)
    validate_index(REGISTRY,key)
    detached_signatures(REGISTRY, key, args.sign, args.minisign)
    if args.previous and args.previous.is_file():
        current = json.loads((REGISTRY / "index.json").read_text())["packages"]
        for entry in json.loads(args.previous.read_text())["packages"]:
            if entry not in current:
                raise ValueError(f"published package changed or disappeared: {entry['id']} {entry['version']}")
    print("Verified package identities, immutable digests and pinned Ed25519 signatures")
