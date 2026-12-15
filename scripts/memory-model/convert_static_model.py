"""Build Naru's compact memory model from the pinned upstream files."""

import argparse
import hashlib
import json
import mmap
import struct
import tempfile
from pathlib import Path


SOURCE_MODEL_SHA256 = "8245ab78ee71dded845a82d2270fcb9e785b29dad0e1619f69d5390c47d9ba00"
SOURCE_TOKENIZER_SHA256 = "11aaf894a4ccf3d95e8830e27c0f8152791fbbff2b988e29a265580b86edd216"
OUTPUT_SHA256 = "f087ad82eac86c9e1a18c274aa6a72e741b3525002433f06bebd14b711620843"
ROWS = 105_879
SOURCE_DIMENSION = 1024
DIMENSION = 128
DEFAULT_OUTPUT = (
    Path(__file__).resolve().parents[2] / "cef-host/memory-model/naru-static-multilingual.nrm"
)


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def read_vocabulary(path):
    tokenizer = json.loads(path.read_bytes())
    model = tokenizer["model"]
    vocab = model["vocab"]
    if model["type"] != "WordPiece" or sorted(vocab.values()) != list(range(ROWS)):
        raise ValueError("expected one WordPiece vocabulary token per embedding row")

    # The added special tokens are aliases of the existing vocabulary IDs.
    for token in tokenizer["added_tokens"]:
        if vocab.get(token["content"]) != token["id"]:
            raise ValueError(f"added token does not alias a vocabulary ID: {token['content']!r}")

    return [token.encode("utf-8") for token in sorted(vocab, key=vocab.__getitem__)]


def write_model(source, vocabulary, output):
    header_size, = struct.unpack_from("<Q", source)
    data_start = 8 + header_size
    tensor = json.loads(source[8:data_start])["embedding.weight"]
    stride = 4 * SOURCE_DIMENSION
    if (
        tensor["dtype"] != "F32"
        or tensor["shape"] != [ROWS, SOURCE_DIMENSION]
        or tensor["data_offsets"] != [0, ROWS * stride]
        or len(source) != data_start + ROWS * stride
    ):
        raise ValueError("unexpected layout for upstream embedding.weight")

    read_row = struct.Struct(f"<{DIMENSION}f").unpack_from
    pack_weights = struct.Struct(f"<{DIMENSION}b").pack
    scale_format = struct.Struct("<f")
    zero_weights = bytes(DIMENSION)
    output.write(struct.pack("<8sII", b"NARUVEC1", ROWS, DIMENSION))
    for token_id, token in enumerate(vocabulary):
        row = read_row(source, data_start + token_id * stride)
        scale_bytes = scale_format.pack(max(map(abs, row)) / 127)
        scale, = scale_format.unpack(scale_bytes)
        # Quantize against the exact scale the decoder reads, with ties to even.
        weights = pack_weights(*(round(value / scale) for value in row)) if scale else zero_weights
        output.write(struct.pack("<H", len(token)))
        output.write(token)
        output.write(scale_bytes)
        output.write(weights)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("weights", type=Path, help="upstream model.safetensors")
    parser.add_argument("tokenizer", type=Path, help="upstream tokenizer.json")
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    args = parser.parse_args()

    for path, expected in (
        (args.weights, SOURCE_MODEL_SHA256), (args.tokenizer, SOURCE_TOKENIZER_SHA256)
    ):
        if sha256(path) != expected:
            raise ValueError(f"SHA-256 mismatch for {path}")

    vocabulary = read_vocabulary(args.tokenizer)
    with tempfile.TemporaryDirectory(dir=args.output.parent) as temp_dir:
        staging = Path(temp_dir) / args.output.name
        with args.weights.open("rb") as weights, staging.open("wb") as output:
            with mmap.mmap(weights.fileno(), 0, access=mmap.ACCESS_READ) as source:
                write_model(source, vocabulary, output)

        digest = sha256(staging)
        if digest != OUTPUT_SHA256:
            raise ValueError(f"unexpected output SHA-256: {digest}")
        staging.replace(args.output)

    print(f"Wrote {args.output} ({digest})")


if __name__ == "__main__":
    main()
