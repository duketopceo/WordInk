"""Opt-in exporter for local dictation history (never committed)."""

from __future__ import annotations

import json
from pathlib import Path


def load_history_pairs(path: Path) -> list[dict]:
    """
    Read WordInk/Hex `history.json` and return training rows.

    Uses `raw_text` as the STT-side transcript and `final_text` as the
    paste-ready completion. Skips raw-only entries and empty strings.
    """
    payload = json.loads(path.read_text(encoding="utf-8"))
    if isinstance(payload, list):
        entries = payload
    elif isinstance(payload, dict):
        entries = payload.get("entries", [])
    else:
        entries = []
    rows: list[dict] = []
    for entry in entries:
        kind = entry.get("kind", "dictation")
        if kind in ("raw", "printed", "recovered"):
            continue
        raw = (entry.get("raw_text") or "").strip()
        final = (entry.get("final_text") or "").strip()
        if not raw or not final or raw == final:
            continue
        processing = entry.get("processing") or {}
        if (processing.get("fallback") or "").strip():
            continue
        profile_prompt = (
            (entry.get("profile_prompt") or "").strip()
            or (processing.get("rewrite_prompt") or "").strip()
            or (processing.get("prompt") or "").strip()
        )
        if not profile_prompt:
            continue
        rows.append(
            {
                "raw": raw,
                "completion": final,
                "profile_prompt": profile_prompt,
                "application": entry.get("application") or "Unknown",
                "vocabulary": [],
                "source": "history",
            }
        )
    return rows