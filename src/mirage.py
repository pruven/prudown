"""Read one file and print Mirage's naming suggestion as JSON."""

import json
import os
import sys
from contextlib import closing
from pathlib import Path


def read_page(path):
    import pypdfium2 as pdfium
    from PIL import Image, ImageOps

    if path.suffix.lower() == ".pdf":
        with pdfium.PdfDocument(path) as pdf:
            if not len(pdf):
                raise ValueError("The PDF has no pages.")
            with closing(pdf[0]) as page:
                width, height = page.get_size()
                with closing(page.render(scale=min(3, 1400 / max(width, height)))) as bitmap:
                    return bitmap.to_pil().convert("RGB")

    with Image.open(path) as source:
        image = ImageOps.exif_transpose(source)
        image.thumbnail((1400, 1400))
        return image.convert("RGB")


def suggest(path):
    import cactus
    from cactus.agent import fetch

    # Cactus verifies its pinned assets on load. With both assets cached, keep
    # Hugging Face in offline mode so an inference never waits for a network call.
    if getattr(sys, "frozen", False):
        assets = Path(sys.executable).parent / "assets"
        weights = assets / "mirage.cact"
        engine = assets / fetch.lib_name()
        if not weights.is_file() or not engine.is_file():
            raise RuntimeError("The installed Mirage files are missing. Reinstall Prudown.")
        os.environ["CACTUS_LIB_PATH"] = str(engine)
        os.environ["HF_HUB_OFFLINE"] = "1"
        model = cactus.Mirage(weights=weights)
    else:
        weights = Path(fetch.cache_dir(fetch.MIRAGE)) / fetch.base_weights(fetch.MIRAGE)
        engine = Path(fetch.engine_cache_dir()) / fetch.lib_name()
        if weights.is_file() and engine.is_file():
            os.environ.setdefault("HF_HUB_OFFLINE", "1")
        model = cactus.Mirage()

    report = model.describe(
        read_page(path),
        sections=["scene", "objects", "text"],
        fields=["bbox", "score"],
        max_objects=6,
        max_text_lines=12,
    )
    for line in sorted(report.get("text", []), key=lambda line: line.get("bbox", [0, 0])[1]):
        value = line.get("string", "").split()
        if len(value) >= 2 and line.get("score", 1) >= 0.45:
            return " ".join(value[:7])

    objects = sorted(report.get("objects", []), key=lambda obj: -obj.get("score", 0))
    names = []
    for obj in objects:
        name = obj.get("name")
        if name and name not in {"text", "text block", "image"} and name not in names and obj.get("score", 0) >= 0.35:
            names.append(name)
        if len(names) == 2:
            break
    if names:
        return " ".join(names)

    scene = report.get("scene", {})
    if isinstance(scene, dict):
        return " ".join(
            scene[key] for key in ("location", "setting", "background")
            if isinstance(scene.get(key), str)
        )
    return scene if isinstance(scene, str) else ""


if __name__ == "__main__":
    try:
        print(json.dumps({"name": suggest(Path(sys.argv[1]))}))
    except ModuleNotFoundError as error:
        print(json.dumps({"error": f"Install the Python dependencies from requirements.txt ({error.name})."}))
    except Exception as error:
        print(json.dumps({"error": str(error)}))
