"""Build the amice mouse-cursor theme from window/assets/amice_pointer.svg.

The theme is an ordinary Xcursor theme, written to ``storage/cursors/amice``.
amice points the compositor and the apps it launches at it through
``XCURSOR_THEME`` / ``XCURSOR_PATH``, so the virtual pointer that drives clicks
is drawn as the amice pointer.

Usage (from the project root):

    python3 -m window.cursor_theme [--out DIR] [--scale 1.0] [--size 24]

Only python3, PyGObject (Rsvg) and pycairo are needed; no xcursorgen.
"""

from __future__ import annotations

import argparse
import warnings
import struct
import sys
from pathlib import Path

warnings.filterwarnings("ignore", category=DeprecationWarning)

ROOT = Path(__file__).resolve().parent.parent
SVG_PATH = ROOT / "window" / "assets" / "amice_pointer.svg"
DEFAULT_OUT = ROOT / "storage" / "cursors"
THEME_NAME = "amice"

# Every cursor name an app or the compositor may ask for. They all resolve to
# the one amice pointer so the cursor looks the same everywhere in the display.
CURSOR_NAMES = [
    "default", "left_ptr", "arrow", "top_left_arrow", "right_ptr", "X_cursor",
    "pointer", "hand", "hand1", "hand2", "pointing_hand", "grab", "grabbing",
    "openhand", "closedhand", "dnd-none", "dnd-move", "dnd-copy", "dnd-link",
    "text", "xterm", "ibeam", "vertical-text", "crosshair", "cross", "tcross",
    "cell", "plus", "wait", "watch", "progress", "left_ptr_watch", "half-busy",
    "help", "question_arrow", "whats_this", "context-menu", "move", "fleur",
    "all-scroll", "size_all", "not-allowed", "crossed_circle", "no-drop",
    "forbidden", "copy", "alias", "link", "zoom-in", "zoom-out",
    "col-resize", "row-resize", "split_h", "split_v", "ew-resize", "ns-resize",
    "nesw-resize", "nwse-resize", "sb_h_double_arrow", "sb_v_double_arrow",
    "h_double_arrow", "v_double_arrow", "bd_double_arrow", "fd_double_arrow",
    "size_hor", "size_ver", "size_bdiag", "size_fdiag", "e-resize", "w-resize",
    "n-resize", "s-resize", "ne-resize", "nw-resize", "se-resize", "sw-resize",
    "top_side", "bottom_side", "left_side", "right_side", "top_left_corner",
    "top_right_corner", "bottom_left_corner", "bottom_right_corner",
]

XCURSOR_IMAGE_TYPE = 0xFFFD0002


def render_svg(svg_path: Path, scale: float):
    """Render the SVG into a cairo ARGB32 surface at ``scale``."""
    import cairo
    import gi

    gi.require_version("Rsvg", "2.0")
    from gi.repository import Rsvg

    handle = Rsvg.Handle.new_from_file(str(svg_path))
    dims = handle.get_dimensions()
    width = max(1, round(dims.width * scale))
    height = max(1, round(dims.height * scale))
    surface = cairo.ImageSurface(cairo.FORMAT_ARGB32, width, height)
    ctx = cairo.Context(surface)
    ctx.scale(width / dims.width, height / dims.height)
    handle.render_cairo(ctx)
    surface.flush()
    return surface


def pixels_of(surface):
    """Return (width, height, stride, bytes) of a cairo ARGB32 surface."""
    return surface.get_width(), surface.get_height(), surface.get_stride(), bytes(surface.get_data())


def alpha_at(data: bytes, stride: int, x: int, y: int) -> int:
    # cairo ARGB32 is native-endian; on little-endian the alpha byte is last.
    return data[y * stride + x * 4 + 3]


def content_bbox(data: bytes, stride: int, width: int, height: int):
    min_x, min_y, max_x, max_y = width, height, -1, -1
    for y in range(height):
        for x in range(width):
            if alpha_at(data, stride, x, y) > 8:
                min_x, max_x = min(min_x, x), max(max_x, x)
                min_y, max_y = min(min_y, y), max(max_y, y)
    if max_x < 0:
        return 0, 0, width, height
    return min_x, min_y, max_x + 1, max_y + 1


def find_tip(data: bytes, stride: int, width: int, height: int, scale: float):
    """Hotspot = the arrow's up-left-most solid pixel (the pointer tip).

    Only the arrow part of the artwork is searched (the label badge sits to
    the lower right of it), so the tip is the pixel minimising x + y.
    """
    limit_x, limit_y = int(46 * scale), int(46 * scale)
    best = None
    for y in range(min(height, limit_y)):
        for x in range(min(width, limit_x)):
            if alpha_at(data, stride, x, y) >= 128:
                score = x + y
                if best is None or score < best[0]:
                    best = (score, x, y)
    if best is None:
        return 0, 0
    return best[1], best[2]


def encode_xcursor(width: int, height: int, xhot: int, yhot: int, nominal: int, argb: bytes) -> bytes:
    """Encode one image as an Xcursor file (premultiplied ARGB, little endian)."""
    header_size = 16
    toc_size = 12
    image_offset = header_size + toc_size
    out = bytearray()
    out += b"Xcur"
    out += struct.pack("<III", header_size, 0x10000, 1)
    out += struct.pack("<III", XCURSOR_IMAGE_TYPE, nominal, image_offset)
    out += struct.pack("<IIIIIIIII", 36, XCURSOR_IMAGE_TYPE, nominal, 1, width, height, xhot, yhot, 0)
    out += argb
    return bytes(out)


def build(out_dir: Path, scale: float, nominal: int) -> Path:
    if not SVG_PATH.is_file():
        raise FileNotFoundError(f"missing pointer artwork: {SVG_PATH}")

    surface = render_svg(SVG_PATH, scale)
    width, height, stride, data = pixels_of(surface)
    tip_x, tip_y = find_tip(data, stride, width, height, scale)

    # Crop away the empty margin so the image is no bigger than the artwork.
    x0, y0, x1, y1 = content_bbox(data, stride, width, height)
    x0, y0 = max(0, x0 - 1), max(0, y0 - 1)
    x1, y1 = min(width, x1 + 1), min(height, y1 + 1)
    crop_w, crop_h = x1 - x0, y1 - y0

    rows = bytearray()
    for y in range(y0, y1):
        start = y * stride + x0 * 4
        rows += data[start:start + crop_w * 4]

    # Xcursor wants little-endian uint32 ARGB; cairo's native layout is that on x86/arm.
    if sys.byteorder != "little":
        swapped = bytearray(len(rows))
        for i in range(0, len(rows), 4):
            swapped[i:i + 4] = rows[i:i + 4][::-1]
        rows = swapped

    xhot, yhot = tip_x - x0, tip_y - y0
    blob = encode_xcursor(crop_w, crop_h, xhot, yhot, nominal, bytes(rows))

    theme_dir = out_dir / THEME_NAME
    cursors_dir = theme_dir / "cursors"
    cursors_dir.mkdir(parents=True, exist_ok=True)

    real = cursors_dir / "left_ptr"
    real.write_bytes(blob)
    for name in CURSOR_NAMES:
        if name == "left_ptr":
            continue
        link = cursors_dir / name
        if link.is_symlink() or link.exists():
            link.unlink()
        link.symlink_to("left_ptr")

    (theme_dir / "index.theme").write_text(
        "[Icon Theme]\nName=amice\nComment=amice agent pointer\nInherits=Adwaita\n"
    )
    print(f"amice cursor theme: {crop_w}x{crop_h}px, hotspot ({xhot},{yhot}) -> {theme_dir}")
    return theme_dir


def main() -> int:
    parser = argparse.ArgumentParser(description="Build the amice Xcursor theme.")
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT, help="cursor theme root (default: storage/cursors)")
    parser.add_argument("--scale", type=float, default=1.0, help="artwork scale (default: 1.0)")
    parser.add_argument("--size", type=int, default=24, help="nominal Xcursor size (default: 24)")
    args = parser.parse_args()
    try:
        build(args.out, args.scale, args.size)
    except Exception as exc:  # noqa: BLE001 - report any build problem to the caller
        print(f"cursor theme build failed: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
