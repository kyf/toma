"""Check local Markdown links and ensure the agreed workspace layout remains intact."""
from pathlib import Path
import re
import sys

root = Path(__file__).resolve().parent.parent
errors = []
for folder in ("crates", "integrations", "docs", "examples", "apps", "tests", "benches", ".github"):
    if not (root / folder).is_dir():
        errors.append(f"Missing {folder}/")
modules = "core runtime engine model capability tool skill context memory knowledge workflow policy sandbox communication coordination storage scheduler observability eval macros".split()
for name in ["toma"] + [f"toma-{module}" for module in modules]:
    if not (root / "crates" / name / "Cargo.toml").is_file():
        errors.append(f"Missing crate {name}")
for doc in root.rglob("*.md"):
    if "target" in doc.relative_to(root).parts:
        continue
    for href in re.findall(r"\]\(([^) ]+)\)", doc.read_text(encoding="utf-8")):
        path = href.split("#", 1)[0]
        if path and "://" not in path and not (doc.parent / path).exists():
            errors.append(f"{doc.relative_to(root)} -> {href}")
if errors:
    sys.exit("\n".join(errors))
print("Local Markdown links and workspace layout OK")
