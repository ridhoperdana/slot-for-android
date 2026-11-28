"""Make a cleaned label opaque (see import_hacks.fill_edges): the app shows transparent
pixels as black. Pale pixels within 8 pixels of the border count as paper.

    python3 fill_edges.py label.png [crop]   # crop: pixels taken off each side first
"""
import sys
from pathlib import Path

from PIL import Image

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from import_hacks import fill_edges  # noqa: E402

if __name__ == '__main__':
    path, crop = sys.argv[1], int(sys.argv[2]) if len(sys.argv) > 2 else 0
    im = Image.open(path)
    if crop:
        im = im.crop((crop, crop, im.width - crop, im.height - crop))
    fill_edges(im, pale_band=8).save(path, optimize=True)
