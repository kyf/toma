"""Assemble an offline guest from trusted Linux CI binaries, without a registry."""
import io
from pathlib import Path
import shutil
import subprocess
import sys
import sysconfig
import tarfile

fixture = Path(__file__).resolve().parents[1] / "examples/business-acceptance/fixture"
stdlib = Path(sysconfig.get_path("stdlib"))
node = shutil.which("node")
if not node:
    sys.exit("Node.js required")
files = {"/usr/bin/python3": Path("/usr/bin/python3"),
         "/usr/bin/timeout": Path("/usr/bin/timeout"), "/usr/bin/node": Path(node)}
for name in ("entry.py", "calc.py", "test_calc.py", "tool.json"):
    files["/opt/toma/" + ("entry" if name == "entry.py" else name)] = fixture / name
for src in stdlib.rglob("*"):
    if (src.is_file() and src.suffix in (".py", ".so") and not src.is_symlink()
            and not {"dist-packages", "site-packages", "test"}.intersection(src.parts)):
        files[str(src)] = src
for path in list(files.values()):
    if path.suffix == ".so" or path.name in ("node", "python3", "timeout"):
        libs = subprocess.check_output(["/usr/bin/ldd", path], text=True)
        if "not found" in libs:
            sys.exit("Missing shared library")
        for token in libs.split():
            if token.startswith("/"):
                files[token] = Path(token)

with tarfile.open(fileobj=sys.stdout.buffer, mode="w|") as tar:
    # docker import can otherwise create implicit parent directories with
    # restrictive modes. The dynamic loader also needs execute permission.
    parents = {folder for path in files for folder in Path(path).parents if folder != Path("/")}
    for folder in sorted(parents, key=lambda path: (len(path.parts), str(path))):
        info = tarfile.TarInfo(str(folder).lstrip("/"))
        info.type = tarfile.DIRTYPE
        info.mode = 0o755
        tar.addfile(info)
    for dest, source in sorted(files.items()):
        data = source.read_bytes()
        info = tarfile.TarInfo(dest.lstrip("/"))
        info.mode = 0o644 if dest.endswith((".py", ".json")) else 0o755
        info.size = len(data)
        tar.addfile(info, io.BytesIO(data))
