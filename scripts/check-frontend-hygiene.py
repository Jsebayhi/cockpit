#!/usr/bin/env python3
"""Static frontend hygiene & SRI check for Cockpit embedded web assets."""

from __future__ import annotations

import re
from pathlib import Path


def fail(msg: str) -> None:
    raise SystemExit(f"Frontend hygiene check failed: {msg}")


def main() -> None:
    root = Path(__file__).resolve().parent.parent
    static_dir = root / "crates" / "cockpitd" / "static"

    for css in sorted((static_dir / "css").glob("*.css")):
        txt = css.read_text(encoding="utf-8")
        if txt.count("{") != txt.count("}"):
            fail(f"Unbalanced braces in {css}")

    html_path = static_dir / "index.html"
    html = html_path.read_text(encoding="utf-8")
    if re.search(r"\bon[a-z]+\s*=", html, re.IGNORECASE):
        fail(f"Inline on*= handler found in {html_path}")

    ext_tags = re.findall(
        r"<(?:script|link)\b[^>]*(?:src|href)\s*=\s*[\"']https?://[^\"']+[\"'][^>]*>",
        html,
        re.IGNORECASE,
    )
    if not ext_tags:
        fail(f"Expected external CDN tags in {html_path}")
    for tag in ext_tags:
        if not re.search(r'integrity\s*=\s*"sha384-[A-Za-z0-9+/=]{64}"', tag):
            fail(f"Missing valid SRI sha384 on external tag: {tag}")
        if not re.search(r'crossorigin\s*=\s*"anonymous"', tag):
            fail(f"Missing crossorigin=anonymous on external tag: {tag}")

    print(f"Frontend hygiene & SRI check passed ({len(ext_tags)} CDN assets verified).")


if __name__ == "__main__":
    main()
