"""Select Simplified Chinese PingFang by internal names and package full WOFF2 faces.

Input files stay untouched. Weight descriptors come from the real subfamily name:
some supplied TTFs mark all faces as OS/2 weight 400.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import re
from pathlib import Path

from fontTools.ttLib import TTFont
from fontTools import subset

WEIGHTS = {"Regular": 400, "Medium": 500, "Semibold": 600}


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--output", type=Path, default=Path(__file__).resolve().parents[1] / "frontend/assets/fonts/pingfang")
    parser.add_argument("--core-only", action="store_true", help="Reuse existing full faces and refresh the UI subset/CSS")
    args = parser.parse_args()
    selected = {}
    for path in sorted(args.source.glob("*.ttf")):
        with TTFont(path, lazy=True) as font:
            family = font["name"].getDebugName(16) or font["name"].getDebugName(1)
            subfamily = font["name"].getDebugName(17) or font["name"].getDebugName(2)
            if family and family.lstrip(".") == "PingFang SC" and subfamily in WEIGHTS:
                if subfamily in selected:
                    raise ValueError(f"Ambiguous {subfamily}: {path}")
                selected[subfamily] = path
    if selected.keys() != WEIGHTS.keys():
        raise ValueError(f"Need Simplified Chinese Regular, Medium and Semibold; found {list(selected)}")
    args.output.mkdir(parents=True, exist_ok=True)
    manifest = {"family": "PingFang SC", "source": "user-provided local font files", "faces": []}
    ui_points = set(range(0x20, 0x100))
    project = Path(__file__).resolve().parents[1]
    for root in (project / "frontend/assets", project / "src-tauri/src/mobile/web"):
        for source in root.iterdir():
            if source.suffix in (".js", ".css", ".html") and "monaco" not in source.name:
                text = source.read_text(encoding="utf-8")
                ui_points.update(ord(char) for char in text if ord(char) > 127)
                ui_points.update(int(value, 16) for value in re.findall(r"\\u([0-9a-fA-F]{4})", text))
    css = ["/* User-supplied SC faces. UI glyphs load first; all other glyphs remain available. */"]
    for subfamily, weight in WEIGHTS.items():
        path = selected[subfamily]
        destination = args.output / f"pingfang-sc-{subfamily.lower()}.woff2"
        with TTFont(path, recalcTimestamp=False) as font:
            cmap = font.getBestCmap()
            if not all(ord(char) in cmap for char in "简体中文工作流计划执行审查ABC123"):
                raise ValueError(f"Missing required UI glyphs: {path}")
            entry = {"sourceFile": path.name, "sourceSha256": sha256(path), "subfamily": subfamily, "cssWeight": weight, "sourceWeightClass": font["OS/2"].usWeightClass, "embeddingFlags": font["OS/2"].fsType, "glyphCount": font["maxp"].numGlyphs, "postScriptName": font["name"].getDebugName(6), "file": destination.name}
            if not args.core_only:
                font.flavor = "woff2"
                font.save(destination)
        with TTFont(destination) as verified:
            if verified["maxp"].numGlyphs != entry["glyphCount"] or verified["OS/2"].fsType != entry["embeddingFlags"]:
                raise ValueError("WOFF2 conversion changed glyph coverage or embedding metadata")
        entry.update(bytes=destination.stat().st_size, sha256=sha256(destination))
        core_points = ui_points.intersection(cmap)
        core_path = args.output / f"pingfang-sc-{subfamily.lower()}-ui.woff2"
        with TTFont(path, recalcTimestamp=False) as core:
            options = subset.Options()
            options.name_IDs = ["*"]
            options.name_languages = ["*"]
            subsetter = subset.Subsetter(options=options)
            subsetter.populate(unicodes=core_points)
            subsetter.subset(core)
            core.flavor = "woff2"
            core.save(core_path)
        with TTFont(core_path) as verified:
            actual_core = set(verified.getBestCmap())
            if not core_points.issubset(actual_core) or not actual_core.issubset(cmap) or verified["OS/2"].fsType != entry["embeddingFlags"]:
                raise ValueError("UI subset did not preserve the requested characters and embedding metadata")
            # Layout closure can retain paired punctuation in addition to requested UI glyphs.
            core_points = actual_core
        other_points = set(cmap).difference(core_points)
        sample = next(point for point in sorted(other_points) if 0x4E00 <= point <= 0x9FFF)
        entry.update(coreFile=core_path.name, coreBytes=core_path.stat().st_size, coreSha256=sha256(core_path), coreCodepoints=len(core_points), totalCodepoints=len(cmap), fallbackSample=chr(sample))
        for css_weight in ([weight, 700] if weight == 600 else [weight]):
            for file, points in ((destination.name, other_points), (core_path.name, core_points)):
                css.append(f'@font-face{{font-family:"PingFang SC";src:url("{file}") format("woff2");font-style:normal;font-weight:{css_weight};font-display:swap;unicode-range:{unicode_ranges(points)}}}')
        manifest["faces"].append(entry)
        print(f"{subfamily}: full {entry['bytes']} bytes, UI {entry['coreBytes']} bytes ({len(core_points)} characters)", flush=True)
    (args.output / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    (args.output / "pingfang.css").write_text("\n".join(css) + "\n", encoding="utf-8")


def unicode_ranges(points: set[int]) -> str:
    ranges = []
    start = end = None
    for point in sorted(points):
        if start is None:
            start = end = point
        elif point == end + 1:
            end = point
        else:
            ranges.append(f"U+{start:X}" if start == end else f"U+{start:X}-{end:X}")
            start = end = point
    if start is not None:
        ranges.append(f"U+{start:X}" if start == end else f"U+{start:X}-{end:X}")
    return ",".join(ranges)


if __name__ == "__main__":
    main()
