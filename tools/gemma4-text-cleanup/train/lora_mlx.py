#!/usr/bin/env python3
"""
MLX LoRA fine-tune for google/gemma-4-E2B-it on Apple Silicon (32 GB class).

Requires: uv sync --extra train-mlx
See tools/gemma4-text-cleanup/README.md
"""

from __future__ import annotations

import argparse
import shutil
import tempfile
import types
from pathlib import Path


def _nonempty_jsonl_lines(path: Path) -> list[str]:
    return [line for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--output-dir", type=Path, default=Path(".local-gemma-training/mlx-out"))
    parser.add_argument("--model", default="google/gemma-4-E2B-it")
    parser.add_argument("--rank", type=int, default=16)
    parser.add_argument("--num-layers", type=int, default=4, help="LoRA target layer count")
    parser.add_argument("--iters", type=int, default=300)
    parser.add_argument("--learning-rate", type=float, default=1e-5)
    args = parser.parse_args()

    try:
        from mlx_lm import lora
    except ImportError as error:
        raise SystemExit(
            "install MLX deps: uv sync --extra train-mlx\n" f"missing: {error}"
        ) from error

    if not args.data.is_file():
        raise SystemExit(f"training JSONL not found: {args.data}")

    train_lines = _nonempty_jsonl_lines(args.data)
    if not train_lines:
        raise SystemExit(f"training JSONL is empty: {args.data}")

    with tempfile.TemporaryDirectory(prefix="wordink-mlx-") as scratch:
        data_dir = Path(scratch)
        (data_dir / "train.jsonl").write_text("\n".join(train_lines) + "\n", encoding="utf-8")
        (data_dir / "valid.jsonl").write_text(train_lines[0] + "\n", encoding="utf-8")

        mlx_args = vars(lora.build_parser().parse_args([]))
        for key, value in lora.CONFIG_DEFAULTS.items():
            if mlx_args.get(key) is None:
                mlx_args[key] = value

        mlx_args["model"] = args.model
        mlx_args["train"] = True
        mlx_args["data"] = str(data_dir)
        mlx_args["adapter_path"] = str(args.output_dir)
        mlx_args["iters"] = args.iters
        mlx_args["batch_size"] = 1
        mlx_args["learning_rate"] = args.learning_rate
        mlx_args["mask_prompt"] = True
        mlx_args["num_layers"] = args.num_layers
        mlx_args["fine_tune_type"] = "lora"

        lora_parameters = dict(mlx_args["lora_parameters"])
        lora_parameters["rank"] = args.rank
        mlx_args["lora_parameters"] = lora_parameters

        args.output_dir.mkdir(parents=True, exist_ok=True)
        lora.run(types.SimpleNamespace(**mlx_args))

    print(f"saved MLX adapter to {args.output_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())