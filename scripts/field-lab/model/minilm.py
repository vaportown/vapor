# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Run MiniLM on the CPU. Only the explicit download command needs the network."""

import argparse
import hashlib
import os
from pathlib import Path
import subprocess
import tempfile

REPO = "sentence-transformers/all-MiniLM-L6-v2"
REV = "1110a243fdf4706b3f48f1d95db1a4f5529b4d41"
FILES = {
    "tokenizer.json": "be50c3628f2bf5bb5e3a7f17b1f74611b2561a3a27eeab05e5aa30f411572037",
    "onnx/model.onnx": "6fd5d72fe4589f189f8ebc006442dbb529bb7ce38f8082112682524616046452",
}


def verify(path: Path, expected: str):
    with path.open("rb") as file:
        if hashlib.file_digest(file, "sha256").hexdigest() != expected:
            raise ValueError(f"{path.name} differs from the pinned model. Choose a fresh directory.")


class MiniLM:
    name = f"{REPO}@{REV}/mean-256-raw-l2-384"

    def __init__(self, folder: Path):
        for source, digest in FILES.items():
            verify(folder / Path(source).name, digest)

        import onnxruntime as ort
        from tokenizers import Tokenizer

        os.environ.setdefault("TOKENIZERS_PARALLELISM", "false")
        self.tokens = Tokenizer.from_file(str(folder / "tokenizer.json"))
        self.tokens.enable_truncation(max_length=256)
        self.tokens.enable_padding(pad_id=0, pad_token="[PAD]")
        config = ort.SessionOptions()
        config.intra_op_num_threads = 2
        config.inter_op_num_threads = 1
        config.add_session_config_entry("session.intra_op.allow_spinning", "0")
        ort.disable_telemetry_events()
        self.session = ort.InferenceSession(str(folder / "model.onnx"), sess_options=config,
                                            providers=["CPUExecutionProvider"])

    def embed(self, texts: list[str]) -> list[list[float]]:
        if not (isinstance(texts, list) and 1 <= len(texts) <= 256 and
                all(isinstance(t, str) and t.strip() and len(t.encode()) <= 8192 for t in texts)):
            raise ValueError("Send 1 to 256 nonempty strings of up to 8192 bytes each.")
        vectors = []
        for offset in range(0, len(texts), 8):
            vectors.extend(self._batch(texts[offset:offset + 8]))
        return vectors

    def _batch(self, texts):
        import numpy as np

        encoded = self.tokens.encode_batch(texts)
        inputs = {
            key: np.asarray([getattr(t, attr) for t in encoded], dtype=np.int64)
            for key, attr in (("input_ids", "ids"), ("attention_mask", "attention_mask"),
                              ("token_type_ids", "type_ids"))
        }
        output = self.session.run(None, {x.name: inputs[x.name] for x in self.session.get_inputs()})[0]
        if output.shape != (*inputs["input_ids"].shape, 384):
            raise ValueError("Unexpected token dimensions.")

        # Average only tokens that belong to the sentence, excluding batch padding.
        mask = inputs["attention_mask"][:, :, None].astype(np.float32)
        pool = np.sum(output * mask, axis=1) / np.sum(mask, axis=1)
        norms = np.linalg.norm(pool, axis=1, keepdims=True)
        if not np.isfinite(norms).all() or not np.all(norms > 0):
            raise ValueError("Empty or nonfinite vectors.")
        return (pool / norms).tolist()


def download(folder: Path):
    folder.mkdir(mode=0o700, parents=True, exist_ok=True)
    for source, digest in FILES.items():
        dest = folder / Path(source).name
        if dest.exists():
            verify(dest, digest)
            continue
        url = f"https://huggingface.co/{REPO}/resolve/{REV}/{source}"
        with tempfile.TemporaryDirectory(dir=folder) as scratch:
            stage = Path(scratch) / dest.name
            subprocess.run(["curl", "-q", "-fsSL", "--proto", "=https", "--proto-redir", "=https",
                            "--retry", "2", "--max-time", "200", "-o", stage, url], check=True)
            verify(stage, digest)
            # A concurrent writer may have installed a file. Never replace it.
            os.link(stage, dest)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="Download and verify the two MiniLM files.")
    parser.add_argument("directory", type=Path)
    directory = parser.parse_args().directory
    try:
        download(directory)
    except (OSError, subprocess.CalledProcessError, ValueError) as error:
        raise SystemExit(f"Could not prepare MiniLM. {error}") from None
    print(f"Verified {MiniLM.name} in {directory}.")
