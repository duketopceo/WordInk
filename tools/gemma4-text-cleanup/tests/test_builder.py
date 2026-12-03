import json
import tempfile
from pathlib import Path

from wordink_gemma4.builder import build_training_rows
from wordink_gemma4.history_export import load_history_pairs


def test_history_export_skips_raw_entries():
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "history.json"
        path.write_text(
            json.dumps(
                {
                    "entries": [
                        {
                            "kind": "dictation",
                            "raw_text": "um hi",
                            "final_text": "Hi",
                            "processing": {
                                "profile": "Chat",
                                "rewrite_prompt": "Use casual tone.",
                            },
                        },
                        {
                            "kind": "raw",
                            "raw_text": "unchanged",
                            "final_text": "unchanged",
                        },
                    ]
                }
            ),
            encoding="utf-8",
        )
        rows = load_history_pairs(path)
        assert len(rows) == 1
        assert rows[0]["completion"] == "Hi"
        assert rows[0]["profile_prompt"] == "Use casual tone."


def test_history_export_skips_rows_with_processing_fallback():
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "history.json"
        path.write_text(
            json.dumps(
                {
                    "entries": [
                        {
                            "kind": "dictation",
                            "raw_text": "um hi",
                            "final_text": "Hi",
                            "processing": {
                                "profile": "Chat",
                                "rewrite_prompt": "Use casual tone.",
                                "fallback": "post-processing timed out",
                            },
                        }
                    ]
                }
            ),
            encoding="utf-8",
        )
        assert load_history_pairs(path) == []


def test_history_export_skips_rows_without_rewrite_prompt():
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "history.json"
        path.write_text(
            json.dumps(
                {
                    "entries": [
                        {
                            "kind": "dictation",
                            "raw_text": "um hi",
                            "final_text": "Hi",
                        }
                    ]
                }
            ),
            encoding="utf-8",
        )
        assert load_history_pairs(path) == []


def test_build_training_rows_includes_synthetic_and_general_slice():
    rows = build_training_rows(
        profile_prompt="Global",
        profile_prompt_is_override=False,
        synthetic=[{"raw": "a", "completion": "A"}],
        history=[],
        general_slice=1.0,
        seed=1,
        style="chat",
    )
    assert any(r["messages"][1]["content"] == "A" for r in rows)
    assert len(rows) >= 2