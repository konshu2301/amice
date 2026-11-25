"""On-screen keystroke card for the amice agent.

Whenever the agent types text, presses a key or fires a shortcut, the Rust
control plane appends one JSON line per action to a private tmpfs log
(``$XDG_RUNTIME_DIR/amice/hud.jsonl``, see ``native/src/hud.rs``). This module,
running inside the desktop shell, tails that log and shows the keystrokes on an
*amice card*: the same purple rounded tile the pointer carries (colours, corner
radius and outline are read from ``window/assets/amice_pointer.svg``). The card
sits right below the pointer's amice tile and follows the agent's virtual
pointer (``storage/pointer.pos``).

* typed text appears as text on the card
* keys and shortcuts appear as key caps, e.g. ``[Ctrl] + [L]``
* a burst of actions builds up one card; it fades out shortly after the last one

The card lives on a full-output, click-through layer-shell OVERLAY surface, so
it never steals pointer or keyboard input and is composited into screenshots
too. Set ``AMICE_KEY_HUD=off`` to turn it off.
"""

from __future__ import annotations

import json
import math
import os
import time
import xml.etree.ElementTree as ET
from dataclasses import dataclass, field
from pathlib import Path
from typing import List, Optional, Tuple

import cairo
import gi

gi.require_version("Gtk", "3.0")
gi.require_version("Gdk", "3.0")
gi.require_version("Pango", "1.0")
gi.require_version("PangoCairo", "1.0")
from gi.repository import Gdk, GLib, Gtk, Pango, PangoCairo

try:
    gi.require_version("GtkLayerShell", "0.1")
    from gi.repository import GtkLayerShell
except Exception:  # layer-shell is optional; the card is simply not shown without it
    GtkLayerShell = None

ROOT = Path(os.environ.get("AMICE_ROOT") or Path(__file__).resolve().parent.parent)
SVG_PATH = Path(__file__).resolve().parent / "assets" / "amice_pointer.svg"
POINTER_FILE = ROOT / "storage" / "pointer.pos"

FONT_FAMILY = "SF Pro Text, Noto Sans, Sans"
TEXT_PT = 10
KEY_PT = 9

CARD_H = 26.0          # outer height, outline included
MIN_W = 48.0           # never narrower than the amice tile
MAX_W = 460.0          # longer text is clipped from the left with an ellipsis
PAD_X = 10.0
GAP = 4.0              # space between the pointer tile and the card
CHIP_H = 18.0
CHIP_PAD_X = 6.0
CHIP_MIN_W = 18.0
CHIP_RADIUS = 5.0
EDGE = 6.0             # keep this far from the output edges

TICK_MS = 25
FADE_IN = 0.12
FADE_OUT = 0.30
HOLD_BASE = 1.6
HOLD_PER_CHAR = 0.025
HOLD_MAX = 4.0
BURST_GAP = 2.0        # a pause longer than this starts a fresh card
MAX_MODEL_CHARS = 240
MAX_MODEL_TOKENS = 24


def hud_file() -> Path:
    """Where the control plane appends keystroke events (mirror of paths::hud_file)."""
    override = os.environ.get("AMICE_HUD_FILE", "").strip()
    if override:
        return Path(override)
    base = os.environ.get("XDG_RUNTIME_DIR") or f"/run/user/{os.getuid()}"
    return Path(base) / "amice" / "hud.jsonl"


def hud_enabled() -> bool:
    return os.environ.get("AMICE_KEY_HUD", "").strip().lower() not in ("0", "off", "false", "no")


# --------------------------------------------------------------------- style


def _hex(color: str) -> Tuple[float, float, float]:
    c = color.strip().lstrip("#")
    if len(c) == 3:
        c = "".join(ch * 2 for ch in c)
    return tuple(int(c[i:i + 2], 16) / 255.0 for i in (0, 2, 4))  # type: ignore[return-value]


@dataclass
class CardStyle:
    fill: Tuple[float, float, float] = (0x59 / 255, 0x43 / 255, 0xEF / 255)
    stroke: Tuple[float, float, float] = (0x8D / 255, 0x7C / 255, 0xFF / 255)
    stroke_width: float = 2.0
    radius: float = 9.0
    # Where the pointer tile sits relative to the pointer hotspot, in pixels.
    tile_dx: float = 21.8
    tile_bottom_dy: float = 44.2


def load_style(svg_path: Path = SVG_PATH) -> CardStyle:
    """Read the amice tile's look from the pointer artwork, so the card matches it."""
    style = CardStyle()
    x, y, h = 37.816, 35.1887, 22.0
    try:
        for el in ET.parse(svg_path).getroot().iter():
            if el.tag.split("}")[-1] != "rect":
                continue
            if el.get("fill"):
                style.fill = _hex(el.get("fill"))
            if el.get("stroke"):
                style.stroke = _hex(el.get("stroke"))
            style.stroke_width = float(el.get("stroke-width", style.stroke_width))
            style.radius = float(el.get("rx", style.radius))
            x, y, h = float(el.get("x", x)), float(el.get("y", y)), float(el.get("height", h))
            break
    except Exception:
        pass
    tip_x, tip_y = 16.0, 14.0  # pointer hotspot in the artwork (matches window.cursor_theme)
    try:
        from window import cursor_theme as ct

        surface = ct.render_svg(ct.SVG_PATH, 1.0)
        w, hh, stride, data = ct.pixels_of(surface)
        tip_x, tip_y = ct.find_tip(data, stride, w, hh, 1.0)
    except Exception:
        pass
    style.tile_dx = x - tip_x
    style.tile_bottom_dy = y + h + style.stroke_width / 2.0 - tip_y
    return style


# --------------------------------------------------------------------- model


@dataclass
class Token:
    kind: str                       # "text" | "keys"
    text: str = ""
    keys: Tuple[str, ...] = field(default_factory=tuple)


@dataclass
class Piece:
    kind: str                       # "text" | "ellipsis" | "chip" | "plus"
    label: str
    width: float
    height: float


def _gap(prev: Optional[Piece], nxt: Piece) -> float:
    if prev is None:
        return 0.0
    if prev.kind == "plus" or nxt.kind == "plus":
        return 3.0
    if prev.kind == "chip" or nxt.kind == "chip":
        return 6.0
    return 0.0


def _rounded_rect(cr: cairo.Context, x: float, y: float, w: float, h: float, r: float) -> None:
    r = max(0.0, min(r, w / 2.0, h / 2.0))
    cr.new_sub_path()
    cr.arc(x + w - r, y + r, r, -math.pi / 2, 0)
    cr.arc(x + w - r, y + h - r, r, 0, math.pi / 2)
    cr.arc(x + r, y + h - r, r, math.pi / 2, math.pi)
    cr.arc(x + r, y + r, r, math.pi, 3 * math.pi / 2)
    cr.close_path()


class _Measure:
    """Measures text with the card's fonts."""

    def __init__(self) -> None:
        self._surface = cairo.ImageSurface(cairo.FORMAT_ARGB32, 1, 1)
        self.cr = cairo.Context(self._surface)
        self.text_font = Pango.FontDescription.from_string(f"{FONT_FAMILY} {TEXT_PT}")
        self.key_font = Pango.FontDescription.from_string(f"{FONT_FAMILY} Semi-Bold {KEY_PT}")

    def size(self, text: str, font: Pango.FontDescription) -> Tuple[float, float]:
        layout = PangoCairo.create_layout(self.cr)
        layout.set_font_description(font)
        layout.set_text(text, -1)
        w, h = layout.get_pixel_size()
        return float(w), float(h)


# ------------------------------------------------------------------- overlay


class KeyHud(Gtk.Window):
    """Click-through overlay that draws the agent's keystrokes under the pointer tile."""

    def __init__(self) -> None:
        if GtkLayerShell is None or not GtkLayerShell.is_supported():
            raise RuntimeError("gtk-layer-shell is not available")
        super().__init__(title="amice keystrokes")
        GtkLayerShell.init_for_window(self)
        GtkLayerShell.set_layer(self, GtkLayerShell.Layer.OVERLAY)
        for edge in (
            GtkLayerShell.Edge.TOP,
            GtkLayerShell.Edge.BOTTOM,
            GtkLayerShell.Edge.LEFT,
            GtkLayerShell.Edge.RIGHT,
        ):
            GtkLayerShell.set_anchor(self, edge, True)
        GtkLayerShell.set_exclusive_zone(self, -1)
        GtkLayerShell.set_keyboard_mode(self, GtkLayerShell.KeyboardMode.NONE)
        try:
            GtkLayerShell.set_namespace(self, "amice-keystrokes")
        except Exception:
            pass

        self.set_name("amice-hud")
        self.set_decorated(False)
        self.set_app_paintable(True)
        self.set_accept_focus(False)
        self.set_can_focus(False)
        screen = self.get_screen()
        visual = screen.get_rgba_visual() if screen is not None else None
        if visual is not None:
            self.set_visual(visual)
        css = Gtk.CssProvider()
        css.load_from_data(b"#amice-hud { background-color: rgba(0, 0, 0, 0); }")
        if screen is not None:
            Gtk.StyleContext.add_provider_for_screen(screen, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)

        self._style = load_style()
        self._measure = _Measure()
        self._log = hud_file()
        self._ino: Optional[int] = None
        self._off = 0
        try:  # events from before this shell started are stale
            st = os.stat(self._log)
            self._ino, self._off = st.st_ino, st.st_size
        except OSError:
            pass

        self._tokens: List[Token] = []
        self._last_event = 0.0
        self._shown_at = 0.0
        self._visible_until = 0.0
        self._alpha = 0.0
        self._fit_key: Optional[tuple] = None
        self._fit: Tuple[List[Piece], float] = ([], 0.0)
        self._pos: Optional[Tuple[float, float]] = None   # smoothed pointer position
        self._target: Optional[Tuple[float, float]] = None

        self.connect("draw", self._on_draw)
        self.connect("realize", self._make_click_through)
        self.connect("map", self._make_click_through)
        self.connect("size-allocate", self._make_click_through)
        GLib.timeout_add(TICK_MS, self._tick)

    # ---- window plumbing

    def _make_click_through(self, *_args) -> None:
        self.input_shape_combine_region(cairo.Region())
        gdk_window = self.get_window()
        if gdk_window is not None:
            gdk_window.input_shape_combine_region(cairo.Region(), 0, 0)

    # ---- event feed

    def _read_events(self) -> List[dict]:
        try:
            st = os.stat(self._log)
        except OSError:
            self._ino, self._off = None, 0
            return []
        if self._ino != st.st_ino or st.st_size < self._off:
            self._ino, self._off = st.st_ino, 0          # new or rotated log: read it all
        if st.st_size == self._off:
            return []
        try:
            with open(self._log, "rb") as fh:
                fh.seek(self._off)
                chunk = fh.read(st.st_size - self._off)
        except OSError:
            return []
        end = chunk.rfind(b"\n")
        if end < 0:                                      # incomplete line; wait for the rest
            return []
        self._off += end + 1
        events = []
        for line in chunk[:end].split(b"\n"):
            try:
                ev = json.loads(line)
            except ValueError:
                continue
            if isinstance(ev, dict):
                events.append(ev)
        return events

    def _apply(self, ev: dict, now: float) -> None:
        kind = ev.get("kind")
        if kind == "text":
            text = "".join(c for c in str(ev.get("text", "")) if c in "\n\t" or c >= " ")
            if not text:
                return
            token = Token("text", text=text)
        elif kind == "keys":
            keys = tuple(str(k) for k in ev.get("keys", []) if str(k))
            if not keys:
                return
            token = Token("keys", keys=keys)
        else:
            return

        if not self._tokens or now - self._last_event > BURST_GAP:
            self._tokens = []                            # a new burst gets a fresh card
            if self._alpha < 0.05:
                self._shown_at = now
                self._pos = None                         # appear right at the pointer
        last = self._tokens[-1] if self._tokens else None
        if token.kind == "text" and last is not None and last.kind == "text":
            self._tokens[-1].text += token.text
        elif token.kind == "keys" and last is not None and last.kind == "keys":
            self._tokens[-1] = token     # a new shortcut replaces the previous one; they never pile up
        else:
            self._tokens.append(token)
        self._trim_model()

        chars = sum(len(t.text) if t.kind == "text" else 3 for t in self._tokens)
        self._visible_until = now + min(HOLD_MAX, HOLD_BASE + HOLD_PER_CHAR * chars)
        self._last_event = now

    def _trim_model(self) -> None:
        while len(self._tokens) > MAX_MODEL_TOKENS:
            self._tokens.pop(0)
        total = sum(len(t.text) for t in self._tokens if t.kind == "text")
        while total > MAX_MODEL_CHARS and self._tokens:
            first = self._tokens[0]
            if first.kind == "text" and total - len(first.text) < MAX_MODEL_CHARS:
                cut = total - MAX_MODEL_CHARS
                first.text = first.text[cut:]
                break
            self._tokens.pop(0)
            total = sum(len(t.text) for t in self._tokens if t.kind == "text")

    # ---- layout

    def _pieces(self, tokens: List[Token], clipped: bool) -> List[Piece]:
        m = self._measure
        pieces: List[Piece] = []
        if clipped:
            w, h = m.size("\u2026", m.text_font)
            pieces.append(Piece("ellipsis", "\u2026", w, h))
        for tok in tokens:
            if tok.kind == "text":
                label = tok.text.replace("\n", "\u21b5").replace("\t", "\u21e5")
                w, h = m.size(label, m.text_font)
                pieces.append(Piece("text", label, w, h))
                continue
            for i, key in enumerate(tok.keys):
                if i:
                    w, h = m.size("+", m.text_font)
                    pieces.append(Piece("plus", "+", w, h))
                w, h = m.size(key, m.key_font)
                pieces.append(Piece("chip", key, max(CHIP_MIN_W, w + 2 * CHIP_PAD_X), h))
        return pieces

    @staticmethod
    def _span(pieces: List[Piece]) -> float:
        total, prev = 0.0, None
        for p in pieces:
            total += _gap(prev, p) + p.width
            prev = p
        return total

    def _fitted(self) -> Tuple[List[Piece], float]:
        key = tuple((t.kind, t.text, t.keys) for t in self._tokens)
        if key == self._fit_key:
            return self._fit
        limit = MAX_W - 2 * PAD_X
        toks = [Token(t.kind, t.text, t.keys) for t in self._tokens]
        clipped = False
        pieces: List[Piece] = []
        span = 0.0
        for _ in range(64):
            pieces = self._pieces(toks, clipped)
            span = self._span(pieces)
            if span <= limit or not toks:
                break
            clipped = True
            first = toks[0]
            if first.kind == "text" and len(first.text) > 1:
                width, _h = self._measure.size(first.text, self._measure.text_font)
                avg = max(1.0, width / len(first.text))
                cut = max(1, int(math.ceil((span - limit) / avg)))
                if cut >= len(first.text):
                    toks.pop(0)
                else:
                    first.text = first.text[cut:]
            else:
                toks.pop(0)
        self._fit_key, self._fit = key, (pieces, span)
        return self._fit

    # ---- animation

    def _read_pointer(self) -> Optional[Tuple[float, float]]:
        try:
            parts = POINTER_FILE.read_text().split()
            return float(int(parts[0])), float(int(parts[1]))
        except Exception:
            return None

    def _tick(self) -> bool:
        try:
            now = time.monotonic()
            for ev in self._read_events():
                self._apply(ev, now)
            if not self._tokens:
                return True
            if now > self._visible_until + FADE_OUT:
                self._tokens, self._alpha, self._fit_key = [], 0.0, None
                self.queue_draw()
                return True

            fade_in = min(1.0, (now - self._shown_at) / FADE_IN)
            fade_in = 1.0 - (1.0 - fade_in) ** 3
            fade_out = 1.0 if now <= self._visible_until else max(0.0, 1.0 - (now - self._visible_until) / FADE_OUT)
            self._alpha = min(fade_in, fade_out)

            target = self._read_pointer() or self._target
            if target is None:
                alloc_w, alloc_h = self.get_allocated_width(), self.get_allocated_height()
                target = (alloc_w / 2.0, alloc_h / 2.0)
            self._target = target
            if self._pos is None:
                self._pos = target
            else:
                dx, dy = target[0] - self._pos[0], target[1] - self._pos[1]
                if abs(dx) < 0.5 and abs(dy) < 0.5:
                    self._pos = target
                else:
                    self._pos = (self._pos[0] + dx * 0.35, self._pos[1] + dy * 0.35)
            self.queue_draw()
        except Exception as exc:  # never let the timer die
            print(f"amice keystroke card: {exc}", flush=True)
        return True

    # ---- drawing

    def _on_draw(self, widget: Gtk.Widget, cr: cairo.Context) -> bool:
        cr.set_operator(cairo.OPERATOR_SOURCE)
        cr.set_source_rgba(0, 0, 0, 0)
        cr.paint()
        cr.set_operator(cairo.OPERATOR_OVER)
        if not self._tokens or self._alpha <= 0.01 or self._pos is None:
            return True

        pieces, span = self._fitted()
        if not pieces:
            return True
        st = self._style
        width = max(MIN_W, span + 2 * PAD_X)
        out_w, out_h = float(widget.get_allocated_width()), float(widget.get_allocated_height())
        px, py = self._pos

        x = px + st.tile_dx
        y = py + st.tile_bottom_dy + GAP
        x = max(EDGE, min(x, out_w - width - EDGE))
        if y + CARD_H + EDGE > out_h:                   # no room below: sit above the pointer tip
            y = py - GAP * 2 - CARD_H
        y = max(EDGE, y)
        y += (1.0 - self._alpha) * 4.0                  # settle upward while fading in

        cr.push_group()
        sw = st.stroke_width
        _rounded_rect(cr, x + sw / 2, y + sw / 2, width - sw, CARD_H - sw, st.radius)
        cr.set_source_rgb(*st.fill)
        cr.fill_preserve()
        cr.set_source_rgb(*st.stroke)
        cr.set_line_width(sw)
        cr.stroke()

        cx, prev = x + PAD_X, None
        for p in pieces:
            cx += _gap(prev, p)
            prev = p
            if p.kind in ("text", "ellipsis", "plus"):
                layout = PangoCairo.create_layout(cr)
                layout.set_font_description(self._measure.text_font)
                layout.set_text(p.label, -1)
                alpha = 1.0 if p.kind == "text" else 0.7
                cr.set_source_rgba(1, 1, 1, alpha)
                cr.move_to(cx, y + (CARD_H - p.height) / 2.0)
                PangoCairo.show_layout(cr, layout)
            else:  # key cap
                chip_y = y + (CARD_H - CHIP_H) / 2.0
                _rounded_rect(cr, cx + 0.5, chip_y + 0.5, p.width - 1, CHIP_H - 1, CHIP_RADIUS)
                cr.set_source_rgba(1, 1, 1, 0.16)
                cr.fill_preserve()
                cr.set_source_rgba(1, 1, 1, 0.42)
                cr.set_line_width(1.0)
                cr.stroke()
                layout = PangoCairo.create_layout(cr)
                layout.set_font_description(self._measure.key_font)
                layout.set_text(p.label, -1)
                tw, th = layout.get_pixel_size()
                cr.set_source_rgba(1, 1, 1, 1)
                cr.move_to(cx + (p.width - tw) / 2.0, chip_y + (CHIP_H - th) / 2.0)
                PangoCairo.show_layout(cr, layout)
            cx += p.width
        cr.pop_group_to_source()
        cr.paint_with_alpha(self._alpha)
        return True
