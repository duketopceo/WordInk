import importlib.util
import tempfile
from pathlib import Path

_LORA_MLX = Path(__file__).resolve().parents[1] / "train" / "lora_mlx.py"
_spec = importlib.util.spec_from_file_location("lora_mlx", _LORA_MLX)
assert _spec and _spec.loader
lora_mlx = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(lora_mlx)


def test_nonempty_jsonl_lines_rejects_blank():
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "train.jsonl"
        path.write_text("  \n\n", encoding="utf-8")
        assert lora_mlx._nonempty_jsonl_lines(path) == []


def test_nonempty_jsonl_lines_keeps_records():
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "train.jsonl"
        path.write_text('{"text":"one"}\n\n{"text":"two"}\n', encoding="utf-8")
        assert len(lora_mlx._nonempty_jsonl_lines(path)) == 2