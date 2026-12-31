#!/usr/bin/env python3
"""Static frontend hygiene & SRI check for Cockpit embedded web assets."""

from __future__ import annotations

import re
import shutil
import subprocess
from html.parser import HTMLParser
from pathlib import Path

SRI_RE = re.compile(r"^sha384-[A-Za-z0-9+/=]{64}$")
IMPORT_FROM_RE = re.compile(r"""\bfrom\s+['"](\./[^'"]+)['"]""")
BARE_IMPORT_RE = re.compile(r"""\bimport\s+['"](\./[^'"]+)['"]""")


def fail(msg: str) -> None:
    raise SystemExit(f"Frontend hygiene check failed: {msg}")


class HygieneParser(HTMLParser):
    def __init__(self, html_path: Path) -> None:
        super().__init__(convert_charrefs=True)
        self.html_path = html_path
        self.in_script = False
        self.script_has_src = False
        self.script_buf: list[str] = []
        self.ext_count = 0

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        tag_l = tag.lower()
        attr_map: dict[str, str] = {}
        for k, v in attrs:
            kl = k.lower()
            if kl.startswith("on"):
                fail(f"Inline {k}= handler found in {self.html_path}")
            attr_map[kl] = v or ""

        if tag_l == "base":
            fail(f"Forbidden <base> tag found in {self.html_path}")

        if tag_l == "script":
            if attr_map.get("type", "").strip().lower() == "importmap":
                fail(f"Forbidden <script type=\"importmap\"> found in {self.html_path}")
            self.in_script = True
            self.script_has_src = bool(attr_map.get("src", "").strip())
            self.script_buf = []

        url = attr_map.get("src" if tag_l == "script" else "href", "").strip()
        url_l = url.lower()
        if tag_l in ("script", "link") and (
            url_l.startswith("http://") or url_l.startswith("https://") or url_l.startswith("//")
        ):
            self.ext_count += 1
            integrity = attr_map.get("integrity", "").strip()
            if not SRI_RE.match(integrity):
                fail(f"Missing valid SRI sha384 on external <{tag_l}> ({url})")
            if attr_map.get("crossorigin", "").strip().lower() != "anonymous":
                fail(f"Missing crossorigin=anonymous on external <{tag_l}> ({url})")

    def handle_data(self, data: str) -> None:
        if self.in_script and not self.script_has_src and data.strip():
            self.script_buf.append(data)

    def handle_endtag(self, tag: str) -> None:
        if tag.lower() == "script" and self.in_script:
            if not self.script_has_src and "".join(self.script_buf).strip():
                fail(f"Forbidden inline <script> body found in {self.html_path}")
            self.in_script = False
            self.script_has_src = False
            self.script_buf = []


def check_ui_rs_registration(root: Path, static_dir: Path) -> None:
    ui_rs = (root / "crates" / "cockpitd" / "src" / "ui.rs").read_text(encoding="utf-8")
    for sub in ("css", "js"):
        for asset in sorted((static_dir / sub).glob(f"*.{sub}")):
            key = f'"{sub}/{asset.name}"'
            if key not in ui_rs:
                fail(f"static/{sub}/{asset.name} is not registered in crates/cockpitd/src/ui.rs")


def check_js_relative_imports(js_dir: Path) -> None:
    js_root = js_dir.resolve()
    for js_file in sorted(js_dir.glob("*.js")):
        txt = js_file.read_text(encoding="utf-8")
        for pattern in (IMPORT_FROM_RE, BARE_IMPORT_RE):
            for match in pattern.finditer(txt):
                rel = match.group(1)
                target = (js_file.parent / rel).resolve()
                if not target.is_file() or js_root not in target.parents:
                    fail(f"Broken relative JS import '{rel}' in {js_file.name}")


def check_js_syntax(js_dir: Path) -> int:
    node = shutil.which("node")
    if node is None:
        print("JS syntax check skipped (node not installed).")
        return 0

    count = 0
    for js_file in sorted(js_dir.glob("*.js")):
        proc = subprocess.run(
            [node, "--input-type=module", "--check"],
            input=js_file.read_bytes(),
            capture_output=True,
            check=False,
        )
        if proc.returncode != 0:
            detail = proc.stderr.decode("utf-8", errors="replace").strip()
            fail(f"JS syntax error in {js_file}: {detail}")
        count += 1
    return count


def main() -> None:
    root = Path(__file__).resolve().parent.parent
    static_dir = root / "crates" / "cockpitd" / "static"

    for css in sorted((static_dir / "css").glob("*.css")):
        txt = css.read_text(encoding="utf-8")
        if txt.count("{") != txt.count("}"):
            fail(f"Unbalanced braces in {css}")

    html_path = static_dir / "index.html"
    parser = HygieneParser(html_path)
    parser.feed(html_path.read_text(encoding="utf-8"))
    parser.close()
    if parser.ext_count == 0:
        fail(f"Expected external CDN tags in {html_path}")

    check_ui_rs_registration(root, static_dir)
    check_js_relative_imports(static_dir / "js")
    js_count = check_js_syntax(static_dir / "js")
    print(
        f"Frontend hygiene & SRI check passed ({parser.ext_count} CDN assets verified, {js_count} JS modules checked)."
    )


if __name__ == "__main__":
    main()
