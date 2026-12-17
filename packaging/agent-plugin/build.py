"""Build the offline Agent Plugins setup skill from the canonical installer."""
import argparse
import json
from pathlib import Path
from zipfile import ZipFile, ZIP_DEFLATED

ROOT = Path(__file__).resolve().parents[2]
SOURCE = ROOT / "skills/stateroot"
PACKAGE = ROOT / "agent-plugin"
NAME = "stateroot-setup"


def files():
    manifest = json.loads((PACKAGE / "plugin.json").read_text(encoding="utf-8"))
    if (manifest.get("$schema") != "https://agent-plugins.org/schemas/1.1.0/plugin.schema.json"
            or manifest.get("name") != NAME or manifest.get("license") != "Apache-2.0"
            or {"skills", "mcpServers", "hooks", "notes"} & manifest.keys()):
        raise SystemExit("Unexpected portable manifest")
    if any((PACKAGE / entry).exists() for entry in ["mcp.json", "hooks.json"]):
        raise SystemExit("The unbound setup plugin cannot install project handlers")
    # Keep the complete setup instructions. ClawHub metadata is specific to
    # that marketplace, and the setup skill must not shadow the daily skill.
    _, header, body = (SOURCE / "SKILL.md").read_text(encoding="utf-8").split("---", 2)
    header = header.split("\nmetadata:", 1)[0].replace("name: stateroot\n", f"name: {NAME}\n")
    # Preserve Markdown hard breaks without trailing spaces in generated files.
    body = body.replace("  \n", "\\\n")
    yield Path("SKILL.md"), f"---{header}\n---{body}".encode()
    for directory in ("scripts", "references", "assets"):
        for file in sorted((SOURCE / directory).rglob("*")):
            if file.is_symlink():
                raise SystemExit(f"Unexpected linked resource: {file}")
            if file.is_file():
                yield file.relative_to(SOURCE), file.read_bytes()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="check generated files without writing")
    parser.add_argument("--zip", type=Path, help="create a new installable archive")
    args = parser.parse_args()
    dest = PACKAGE / "skills" / NAME
    resources = dict(files())
    expected = {dest / rel for rel in resources}
    if (PACKAGE / "skills").is_symlink():
        raise SystemExit("Setup resources must be contained in the package")
    for file in (PACKAGE / "skills").rglob("*"):
        if file.is_symlink() or (file.is_file() and file not in expected):
            raise SystemExit(f"Unexpected package resource: {file}")
    for rel, data in resources.items():
        target = dest / rel
        if args.check:
            if not target.is_file() or target.read_bytes() != data:
                raise SystemExit(f"Refresh {target} with python3 packaging/agent-plugin/build.py")
        else:
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)
            if target.suffix == ".sh":
                target.chmod(0o755)
    if args.zip:
        with ZipFile(args.zip, "x", ZIP_DEFLATED) as archive:
            archive.write(PACKAGE / "plugin.json", "plugin.json")
            for rel in resources:
                archive.write(dest / rel, (dest / rel).relative_to(PACKAGE))


if __name__ == "__main__":
    main()
