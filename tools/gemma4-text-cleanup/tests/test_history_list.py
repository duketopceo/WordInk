import json
import tempfile
from pathlib import Path

from wordink_gemma4.history_export import load_history_pairs


def test_history_export_accepts_top_level_list():
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "history.json"
        path.write_text(
            json.dumps(
                [
                    {
                        "kind": "dictation",
                        "raw_text": "hello",
                        "final_text": "Hello.",
                    }
                ]
            ),
            encoding="utf-8",
        )
        rows = load_history_pairs(path)
        assert len(rows) == 1
        assert rows[0]["completion"] == "Hello."