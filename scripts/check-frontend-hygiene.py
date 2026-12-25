#!/usr/bin/env python3
"""Static frontend hygiene & SRI check for Cockpit embedded web assets."""

from __future__ import annotations

import re
from pathlib import Path


def main() -> None:
    root = Path(__file__).resolve().parent.parent
    static_dir = root / "crates" / "cockpitd" / "static"

    for css in sorted((static_dir / "css").glob("*.css")):
        txt = css.read_text(encoding="utf-8")
        assert txt.count("{") == txt.count("}"), f"Unbalanced braces in {css}"

    html_path = static_dir / "index.html"
    html = html_path.read_text(encoding="utf-8")
    assert not re.search(r"\bon[a-z]+\s*=", html), f"Inline on*= handler found in {html_path}"

    cdn_tags = re.findall(r"<(?:script|link)\b[^>]*cdn\.jsdelivr\.net[^>]*>", html)
    assert cdn_tags, f"Expected jsDelivr CDN tags in {html_path}"
    for tag in cdn_tags:
        assert 'integrity="sha384-' in tag, f"Missing SRI sha384 on CDN tag: {tag}"
        assert 'crossorigin="anonymous"' in tag, f"Missing crossorigin=anonymous on CDN tag: {tag}"

    print(f"Frontend hygiene & SRI check passed ({len(cdn_tags)} CDN assets verified).")


if __name__ == "__main__":
    main()
