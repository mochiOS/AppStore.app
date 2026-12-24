"""Read-only catalog for the Linux preview."""
import json
import tomllib
from pathlib import Path

apps = []
icons = {}
for manifest in sorted(Path(__file__).resolve().parents[1].glob("*/manifest.toml")):
    with manifest.open("rb") as source:
        data = tomllib.load(source)
    package = data.get("package", {})
    info = data.get("application", {})
    icon = manifest.parent / "appicon.png"
    if manifest.parent == Path(__file__).resolve().parent or package.get("kind") != "application" or not icon.is_file() or icon.is_symlink():
        continue
    bundle = package["id"]
    path = f"/api/v1/apps/{bundle}/releases/local/listing/assets/icon"
    icons[path] = str(icon)
    apps.append(dict(bundle_id=bundle, name=package["name"], version=package["version"],
                     developer=package.get("vendor", ""), description=info.get("description", ""),
                     icon=path))
print(json.dumps(dict(sections=[dict(title="", apps=apps)], icons=icons)))
