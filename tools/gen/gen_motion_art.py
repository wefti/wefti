#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Generate the weaver-bird art for the live output of the native `wefti` commands.

The script traces two original vector files:

- `assets/brand/wefti-mark-light.svg`, the Wefti mark. It gives the nest
  bands, the knot, the leaves, the twig, and the nest silhouette.
- `tools/gen/weaver-bird.svg`, the weaver bird in side view, in mark units.

The script poses the bird with affine transforms and rasterizes each frame
into sub-cells: 2 columns and 4 rows of sub-cells for each terminal cell,
with 4 x 4 coverage samples for each sub-cell. It then converts each cell to
one glyph of 1-cell width:

- a quadrant block glyph (`▘▝▀▖▌▞▛▗▚▐▜▄▙▟█`) with a foreground role and a
  background role, or
- a braille glyph (U+2800 to U+28FF) with one foreground role, for a cell
  that holds only thin lines (strands, legs, the warp).

The output is `crates/wefti-cli/src/motion/generated_art.rs`. The script uses
the Python standard library only, and the output is the same on each run.

Usage:
    python3 tools/gen/gen_motion_art.py            # write the Rust file
    python3 tools/gen/gen_motion_art.py --check    # fail if the file is stale
    python3 tools/gen/gen_motion_art.py --preview <dir>
        # also write contact-sheet PNG files and ANSI samples to <dir>
"""

from __future__ import annotations

import argparse
import math
import re
import struct
import sys
import zlib
from collections import deque
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
HERE = Path(__file__).resolve().parent
MARK_SVG = ROOT / "assets" / "brand" / "wefti-mark-light.svg"
BIRD_SVG = HERE / "weaver-bird.svg"
OUT = ROOT / "crates" / "wefti-cli" / "src" / "motion" / "generated_art.rs"

# ---------------------------------------------------------------------------
# Brand tokens and colour roles
# ---------------------------------------------------------------------------

# Tokens from `assets/brand/README.md`. `fail` is `--fail` in `site/styles.css`.
BRAND = {
    "dark": {"bg": "#0C0F12", "ink": "#F3EFE8", "ink2": "#ABA79E",
             "accent": "#D99B43", "pass": "#5EC98E", "fail": "#E86B66"},
    "light": {"bg": "#F5F1E8", "ink": "#13171D", "ink2": "#4A4E54",
              "accent": "#9A5B13", "pass": "#166C41", "fail": "#B92B27"},
}


def hex_rgb(value: str) -> tuple[int, int, int]:
    return (int(value[1:3], 16), int(value[3:5], 16), int(value[5:7], 16))


def mix(a, b, k):
    return tuple(int(math.floor(x + (y - x) * k + 0.5)) for x, y in zip(a, b))


class Tokens:
    """The brand tokens of one theme, with the light and deep mix ends."""

    def __init__(self, theme: str):
        for name, value in BRAND[theme].items():
            setattr(self, "leaf" if name == "pass" else name, hex_rgb(value))
        self.dark = theme == "dark"
        # The light end is ink in the dark theme and bg in the light theme.
        self.light = self.ink if self.dark else self.bg
        self.deep = self.bg if self.dark else self.ink

    def pick(self, dark_value, light_value):
        return dark_value if self.dark else light_value

    def up(self, kd, kl):
        return mix(self.accent, self.light, self.pick(kd, kl))

    def down(self, kd, kl):
        return mix(self.accent, self.deep, self.pick(kd, kl))

    def strand(self, depth):
        k = self.pick(0.46 + 0.54 * depth, 0.42 + 0.56 * depth)
        return mix(self.bg, self.ink, k)


# Each role: enum name, code in sprite strings, thin flag, colour recipe,
# 16-colour ANSI index (None: draw nothing), and its documentation.
ROLES = [
    ("Clear", ".", False, lambda T: T.bg, None,
     "The terminal background. Write no colour for this role."),
    ("Body", "A", False, lambda T: T.accent, 3, "Body and head of the bird: `accent`."),
    ("Belly", "b", False, lambda T: T.up(0.30, 0.38), 11, "Belly of the bird."),
    ("Crown", "c", False, lambda T: T.up(0.18, 0.16), 11, "Crown of the head."),
    ("Tail", "t", False, lambda T: T.down(0.32, 0.24), 3, "Tail feathers."),
    ("Wing", "w", False, lambda T: T.down(0.44, 0.40), 3, "Near wing."),
    ("Coverts", "v", False, lambda T: T.down(0.22, 0.18), 3, "Wing coverts, the top of the wing."),
    ("FarWing", "W", False, lambda T: T.down(0.62, 0.55), 8, "Far wing, visible in flight."),
    ("Mask", "m", False, lambda T: T.down(0.56, 0.74), 8, "Dark face mask around the eye."),
    ("Glint", "g", False, lambda T: T.light, 15, "Eye glint."),
    ("Beak", "k", False, lambda T: T.pick(T.ink2, mix(T.ink2, T.ink, 0.45)), 7, "Upper beak."),
    ("BeakLower", "j", False, lambda T: T.pick(mix(T.ink2, T.deep, 0.28), T.ink2), 8, "Lower beak."),
    ("Leg", "l", True, lambda T: T.pick(mix(T.ink2, T.deep, 0.1), T.ink2), 7, "Near leg and toes."),
    ("FarLeg", "f", True, lambda T: mix(T.ink2, T.deep, T.pick(0.5, 0.25)), 8, "Far leg and toes."),
    ("Branch", "B", False, lambda T: mix(T.bg, T.ink2, T.pick(0.8, 0.85)), 8, "Branch and twig."),
    ("Leaf", "L", False, lambda T: mix(T.bg, T.leaf, T.pick(0.5, 0.55)), 2, "Leaves: `bg` to `pass`."),
    ("Warp", "r", True, lambda T: mix(T.bg, T.ink2, T.pick(0.42, 0.38)), 8,
     "Warp threads of the nest frame."),
    ("Rim", "R", True, lambda T: mix(T.bg, T.ink, T.pick(0.66, 0.70)), 7, "Rim of the nest."),
    ("Far", "1", True, lambda T: T.strand(0.15), 8, "Woven strand at the side of the nest."),
    ("Mid", "2", True, lambda T: T.strand(0.55), 7, "Woven strand between the side and the front."),
    ("Near", "3", True, lambda T: T.strand(0.95), 15, "Woven strand at the front of the nest."),
    ("Hollow", "h", False, lambda T: mix(T.bg, T.ink, 0.07), None, "Shadow inside the nest opening."),
    ("Glow", "G", True, lambda T: mix(T.accent, T.ink, T.pick(0.5, 0.18)), 11,
     "Carried strand and the weave front."),
    ("Fail", "X", True, lambda T: T.fail, 9, "Loose strand after a failure."),
]
R = {name: index for index, (name, *_rest) in enumerate(ROLES)}
CODE = [code for _name, code, *_rest in ROLES]
THIN = [thin for _name, _code, thin, *_rest in ROLES]
RGB = {theme: [recipe(Tokens(theme)) for _n, _c, _t, recipe, _a, _d in ROLES] for theme in ("dark", "light")}
CLEAR = R["Clear"]
HOLLOW = R["Hollow"]
# Braille foreground priority when one cell holds several thin roles.
THIN_PRIORITY = [R[n] for n in ("Fail", "Glow", "Near", "Mid", "Far", "Rim", "Leg", "FarLeg", "Warp")]


def role_distance(a: int, b: int) -> int:
    total = 0
    for theme in ("dark", "light"):
        total += sum((x - y) ** 2 for x, y in zip(RGB[theme][a], RGB[theme][b]))
    return total


# ---------------------------------------------------------------------------
# Deterministic geometry helpers
# ---------------------------------------------------------------------------

def snap(value: float) -> float:
    """Round to a binary grid, so that libm differences cannot change a sample."""
    return round(value * 4096.0) / 4096.0


def cos_deg(deg: float) -> float:
    return round(math.cos(math.radians(deg)) * 2.0**30) / 2.0**30


def sin_deg(deg: float) -> float:
    return round(math.sin(math.radians(deg)) * 2.0**30) / 2.0**30


IDENTITY = (1.0, 0.0, 0.0, 1.0, 0.0, 0.0)


def mat_mul(a, b):
    return (
        a[0] * b[0] + a[2] * b[1], a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3], a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4], a[1] * b[4] + a[3] * b[5] + a[5],
    )


def translate(x, y):
    return (1.0, 0.0, 0.0, 1.0, x, y)


def rotate(deg):
    c, s = cos_deg(deg), sin_deg(deg)
    return (c, s, -s, c, 0.0, 0.0)


def scale(x, y=None):
    return (x, 0.0, 0.0, x if y is None else y, 0.0, 0.0)


def about(px, py, m):
    return mat_mul(translate(px, py), mat_mul(m, translate(-px, -py)))


def apply(m, x, y):
    return (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])


def clamp(v, lo, hi):
    return lo if v < lo else hi if v > hi else v


def smooth(u):
    return u * u * (3 - 2 * u)


# ---------------------------------------------------------------------------
# SVG input
# ---------------------------------------------------------------------------

TOKEN = re.compile(r"[MLCZmlcz]|-?\d*\.?\d+(?:e-?\d+)?")


def flatten_cubic(out, p0, p1, p2, p3, depth=0):
    def dist(p, a, b):
        dx, dy = b[0] - a[0], b[1] - a[1]
        length = math.hypot(dx, dy)
        if length < 1e-9:
            return math.hypot(p[0] - a[0], p[1] - a[1])
        return abs((p[0] - a[0]) * dy - (p[1] - a[1]) * dx) / length

    if depth > 12 or max(dist(p1, p0, p3), dist(p2, p0, p3)) < 0.03:
        out.append(p3)
        return

    def mid(a, b):
        return ((a[0] + b[0]) / 2, (a[1] + b[1]) / 2)

    p01, p12, p23 = mid(p0, p1), mid(p1, p2), mid(p2, p3)
    p012, p123 = mid(p01, p12), mid(p12, p23)
    m = mid(p012, p123)
    flatten_cubic(out, p0, p01, p012, m, depth + 1)
    flatten_cubic(out, m, p123, p23, p3, depth + 1)


def parse_path(d: str) -> list[list[tuple[float, float]]]:
    tokens = TOKEN.findall(d)
    rings: list[list[tuple[float, float]]] = []
    pos = (0.0, 0.0)
    cmd = None
    i = 0

    def num():
        nonlocal i
        i += 1
        return float(tokens[i - 1])

    while i < len(tokens):
        if tokens[i].isalpha():
            cmd = tokens[i]
            i += 1
        if cmd in ("M", "m"):
            p = (pos[0] + num(), pos[1] + num()) if cmd == "m" else (num(), num())
            rings.append([p])
            pos = p
            cmd = "l" if cmd == "m" else "L"
        elif cmd in ("L", "l"):
            p = (pos[0] + num(), pos[1] + num()) if cmd == "l" else (num(), num())
            rings[-1].append(p)
            pos = p
        elif cmd in ("C", "c"):
            base = pos if cmd == "c" else (0.0, 0.0)
            c1 = (base[0] + num(), base[1] + num())
            c2 = (base[0] + num(), base[1] + num())
            p = (base[0] + num(), base[1] + num())
            flatten_cubic(rings[-1], pos, c1, c2, p)
            pos = p
        elif cmd in ("Z", "z"):
            pos = rings[-1][0]
        else:
            raise SystemExit(f"unsupported SVG path command {cmd!r}")
    return rings


def svg_attr(tag: str, name: str):
    m = re.search(rf'\s{name}="([^"]*)"', tag)
    return m.group(1) if m else None


def load_bird(text: str) -> dict:
    parts = {}
    for m in re.finditer(r"<(path|circle)\b[^>]*>", text):
        tag = m.group(0)
        part_id = svg_attr(tag, "id")
        if not part_id:
            continue
        if m.group(1) == "circle":
            cx, cy, r = (float(svg_attr(tag, k)) for k in ("cx", "cy", "r"))
            rings = [[(cx + r * cos_deg(360 * k / 24), cy + r * sin_deg(360 * k / 24)) for k in range(24)]]
            parts[part_id] = {"rings": rings, "center": (cx, cy)}
        else:
            parts[part_id] = {"rings": parse_path(svg_attr(tag, "d")), "stroke": svg_attr(tag, "data-stroke") is not None}
    return parts


# The mark is one even-odd path. These are the indexes of its subpaths.
MARK_SUBPATHS = 21
OUTER, KNOT = 0, 2
LEAVES = (1, 3)
BANDS = (5, 4, 6, 7, 8, 10, 13, 14, 15, 16, 19, 20)
INNER_BIRD = (9, 11, 12, 17, 18)


def load_mark(text: str) -> list[list[tuple[float, float]]]:
    m = re.search(r'\sd="([^"]+)"', text)
    if not m:
        raise SystemExit(f"{MARK_SVG}: no path data")
    rings = parse_path(m.group(1))
    if len(rings) != MARK_SUBPATHS:
        raise SystemExit(f"{MARK_SVG}: expected {MARK_SUBPATHS} subpaths, found {len(rings)}")
    return rings


# ---------------------------------------------------------------------------
# Rasterizer
# ---------------------------------------------------------------------------

SS = 4  # coverage samples on each side of one sub-cell


def scan(rings, rule, width, height):
    """Yield (row, first, end) spans of pixels whose centres are inside the rings."""
    rows: dict[int, list] = {}
    for ring in rings:
        n = len(ring)
        for k in range(n):
            x0, y0 = ring[k]
            x1, y1 = ring[(k + 1) % n]
            if y0 == y1:
                continue
            lo, hi = (y0, y1) if y0 < y1 else (y1, y0)
            first = max(0, math.ceil(lo - 0.5))
            last = min(height - 1, math.ceil(hi - 0.5) - 1)
            for r in range(first, last + 1):
                rows.setdefault(r, []).append((x0, y0, x1, y1))
    for r in sorted(rows):
        yc = r + 0.5
        xs = []
        for x0, y0, x1, y1 in rows[r]:
            if (y0 <= yc < y1) or (y1 <= yc < y0):
                xs.append((x0 + (yc - y0) * (x1 - x0) / (y1 - y0), 1 if y1 > y0 else -1))
        xs.sort()
        wind = 0
        for k in range(len(xs) - 1):
            wind = wind + xs[k][1] if rule == "nonzero" else (wind + 1) % 2
            if wind != 0:
                c0 = max(0, math.ceil(xs[k][0] - 0.5))
                c1 = min(width, math.ceil(xs[k + 1][0] - 0.5))
                if c1 > c0:
                    yield r, c0, c1


class Canvas:
    """A grid of sub-cells. One terminal cell holds 2 x 4 sub-cells."""

    def __init__(self, cols, rows, x0, y0, units_scale):
        self.cols, self.rows = cols, rows
        self.w, self.h = 2 * cols, 4 * rows
        self.x0, self.y0, self.k = x0, y0, units_scale

    def to_sub(self, x, y):
        return (snap((x - self.x0) * self.k), snap((y - self.y0) * self.k))

    def to_units(self, sx, sy):
        return (self.x0 + sx / self.k, self.y0 + sy / self.k)

    def fill(self, rings, m=IDENTITY, rule="nonzero", keep=None):
        pts = [[tuple(v * SS for v in self.to_sub(*apply(m, x, y))) for x, y in ring] for ring in rings]
        counts: dict[int, int] = {}
        for r, c0, c1 in scan(pts, rule, self.w * SS, self.h * SS):
            for c in range(c0, c1):
                if keep is not None and not keep(*self.to_units((c + 0.5) / SS, (r + 0.5) / SS)):
                    continue
                idx = (r // SS) * self.w + c // SS
                counts[idx] = counts.get(idx, 0) + 1
        return {i: counts[i] / (SS * SS) for i in sorted(counts)}

    def stroke(self, line, width, m=IDENTITY):
        """Stroke a polyline. `width` is in sub-cells, one value or one per point.

        Returns {sub-cell: (coverage, position along the line from 0 to 1)}.
        """
        pts = [tuple(v * SS for v in self.to_sub(*apply(m, x, y))) for x, y in line]
        widths = width if isinstance(width, list) else [width] * len(pts)
        cum = [0.0]
        for k in range(1, len(pts)):
            cum.append(cum[-1] + math.hypot(pts[k][0] - pts[k - 1][0], pts[k][1] - pts[k - 1][1]))
        total = cum[-1] or 1.0
        best: dict[tuple[int, int], tuple[float, float]] = {}
        for k in range(len(pts) - 1):
            (ax, ay), (bx, by) = pts[k], pts[k + 1]
            ha, hb = widths[k] * SS / 2, widths[k + 1] * SS / 2
            reach = max(ha, hb)
            dx, dy = bx - ax, by - ay
            seg2 = dx * dx + dy * dy or 1.0
            for r in range(max(0, math.floor(min(ay, by) - reach)), min(self.h * SS, math.ceil(max(ay, by) + reach) + 1)):
                yc = r + 0.5
                for c in range(max(0, math.floor(min(ax, bx) - reach)), min(self.w * SS, math.ceil(max(ax, bx) + reach) + 1)):
                    xc = c + 0.5
                    t = clamp(((xc - ax) * dx + (yc - ay) * dy) / seg2, 0.0, 1.0)
                    d = math.hypot(xc - ax - t * dx, yc - ay - t * dy)
                    if d <= ha + (hb - ha) * t:
                        u = (cum[k] + t * math.sqrt(seg2 if dx or dy else 0.0)) / total
                        old = best.get((r, c))
                        if old is None or d < old[0]:
                            best[(r, c)] = (d, u)
        acc: dict[int, list[float]] = {}
        for (r, c), (_d, u) in best.items():
            idx = (r // SS) * self.w + c // SS
            a = acc.setdefault(idx, [0.0, 0.0])
            a[0] += 1
            a[1] += u
        return {i: (acc[i][0] / (SS * SS), acc[i][1] / acc[i][0]) for i in sorted(acc)}

    def point(self, x, y):
        sx, sy = self.to_sub(x, y)
        cx, cy = math.floor(sx), math.floor(sy)
        if 0 <= cx < self.w and 0 <= cy < self.h:
            return {cy * self.w + cx: 1.0}
        return {}


class Comp:
    """Role coverage for each sub-cell, composited in painter's order."""

    def __init__(self, px=None):
        self.px: dict[int, dict[int, float]] = {k: dict(v) for k, v in (px or {}).items()}

    def copy(self):
        return Comp(self.px)

    def paint(self, cov, role):
        for idx, c in cov.items():
            c = min(1.0, c[0] if isinstance(c, tuple) else c)
            if c <= 0:
                continue
            d = self.px.setdefault(idx, {})
            for k in list(d):
                d[k] *= 1.0 - c
            r = role if isinstance(role, int) else role[idx]
            d[r] = d.get(r, 0.0) + c


# ---------------------------------------------------------------------------
# Cell quantizer
# ---------------------------------------------------------------------------

QUADRANT = " ▘▝▀▖▌▞▛▗▚▐▜▄▙▟█"  # index bits: 1 top-left, 2 top-right, 4 bottom-left, 8 bottom-right
BRAILLE_BIT = {(0, 0): 0x01, (0, 1): 0x02, (0, 2): 0x04, (1, 0): 0x08,
               (1, 1): 0x10, (1, 2): 0x20, (0, 3): 0x40, (1, 3): 0x80}
BLANK = (" ", CLEAR, CLEAR)


def boost(role: int) -> float:
    if role == R["Glint"]:
        return 4.0
    return 3.0 if THIN[role] else 1.0


def winner(cov: dict[int, float], area: float) -> int:
    best, score = CLEAR, area - sum(cov.values())
    for role in sorted(cov):
        s = cov[role] * boost(role)
        if s > score:
            best, score = role, s
    return best


def quantize_cell(comp: Comp, w: int, cx: int, cy: int):
    subs = {}
    for sy in range(4):
        for sx in range(2):
            subs[(sx, sy)] = comp.px.get((cy * 4 + sy) * w + cx * 2 + sx, {})
    roles = {k: winner(v, 1.0) for k, v in subs.items()}
    ink = [r for r in roles.values() if r not in (CLEAR, HOLLOW)]
    if not ink and HOLLOW not in roles.values():
        return BLANK
    if ink and all(THIN[r] for r in ink):
        counts = {r: ink.count(r) for r in ink}
        fg = max(counts, key=lambda r: (counts[r], -THIN_PRIORITY.index(r)))
        bits = sum(BRAILLE_BIT[k] for k, r in roles.items() if THIN[r])
        rest = [r for r in roles.values() if not THIN[r]]
        bg = HOLLOW if rest.count(HOLLOW) >= max(2, rest.count(CLEAR)) else CLEAR
        return (chr(0x2800 + bits), fg, bg)
    return block_cell(subs, roles)


def sub_mask(subs):
    """Bit (sy * 2 + sx) is set for each foreground sub-cell (sx, sy)."""
    return sum(1 << (sy * 2 + sx) for sx, sy in subs)


def two_colour_blocks():
    """Block glyphs over the 2 x 4 sub-cells, in order of preference for equal errors."""
    blocks = [("█", sub_mask((x, y) for x in range(2) for y in range(4)))]
    for bits in (3, 12, 5, 10, 1, 2, 4, 8, 6, 9, 7, 11, 13, 14):
        subs = [(k % 2, 2 * (k // 2) + dy) for k in range(4) if bits & (1 << k) for dy in (0, 1)]
        blocks.append((QUADRANT[bits], sub_mask(subs)))
        if bits == 12:
            # Lower three quarters and lower quarter: 4 rows for each cell on a horizontal edge.
            blocks.append(("▆", sub_mask((x, y) for x in range(2) for y in (1, 2, 3))))
            blocks.append(("▂", sub_mask([(0, 3), (1, 3)])))
    return blocks


BLOCKS = two_colour_blocks()
BLOCK_MASK = dict(BLOCKS)
BACKGROUND_ONLY = (CLEAR, HOLLOW)


def block_cell(subs, roles):
    weights = {}
    for (sx, sy), cov in subs.items():
        role = roles[(sx, sy)]
        weights[(sx, sy)] = 0.5 + (cov.get(role, 0.0) if role != CLEAR else 1.0 - sum(cov.values()))
    keys = [(sx, sy) for sy in range(4) for sx in range(2)]
    distinct = sorted(set(roles.values()))
    if len(distinct) == 1:
        role = distinct[0]
        return ("█", role, CLEAR) if role not in BACKGROUND_ONLY else (" ", CLEAR, role)
    best = None
    for fg in distinct:
        if fg == CLEAR:
            continue
        for bg in distinct + ([CLEAR] if CLEAR not in distinct else []):
            # Hollow is a foreground only on the clear background, at the edge of the opening.
            if bg == fg or (fg == HOLLOW and bg != CLEAR):
                continue
            for rank, (glyph, mask) in enumerate(BLOCKS):
                if glyph == "█":
                    continue
                cost = 0.0
                for k, key in enumerate(keys):
                    want = fg if mask & (1 << k) else bg
                    have = roles[key]
                    if have != want:
                        cost += role_distance(have, want) * weights[key]
                if best is None or (cost, rank) < (best[0], best[1]):
                    best = (cost, rank, glyph, fg, bg)
    # A single colour on the clear background can also be the best choice.
    for fg in distinct:
        if fg in BACKGROUND_ONLY:
            continue
        cost = sum(role_distance(roles[key], fg) * weights[key] for key in keys if roles[key] != fg)
        if best is None or (cost, 0) < (best[0], best[1]):
            best = (cost, 0, "█", fg, CLEAR)
    if best is None:
        return BLANK
    return best[2], best[3], best[4]


def quantize(comp: Comp, canvas: Canvas):
    return [[quantize_cell(comp, canvas.w, cx, cy) for cx in range(canvas.cols)] for cy in range(canvas.rows)]


# ---------------------------------------------------------------------------
# Scene layout, in mark units (the mark is 128 units square)
# ---------------------------------------------------------------------------

COLS, ROWS = 38, 13
SCENE_X0, SCENE_Y0 = -56.0, -5.0
SCENE_SCALE = 0.4  # sub-cells per unit: 190 x 130 units fill 76 x 52 sub-cells
BIRD_SCALE = 1.45
NEST_AXIS_X = 64.0
OPENING_CENTER = (64.0, 82.0)
TWIG_Y = 27.2
RIM = 3.4
MERIDIANS = (-84, 84, -60, 60, -34, 34, -10, 14)
BRANCH = [(44, 20.6), (32, 21.6), (22, 25), (12, 31.5), (2, 38.5), (-8, 43.4), (-20, 45.6), (-34, 46.4), (-48, 46.8)]
BRANCH_WIDTH = [8.2, 7.6, 7, 6.4, 5.8, 5.2, 4.8, 4.4, 4]
NEST_STAGES = 48
WARP_END, WEFT_END = 0.2, 0.9

# Stations: where the bird stands, in mark units, with its posture.
PERCH = {"x": -14, "y": 42.4, "facing": 1, "angle": -4, "head": 4}
ANCHOR = {"x": 47, "y": 37, "facing": 1, "angle": -36, "head": 26, "bands": ()}
TRIPS = [
    {"x": 43, "y": 50, "facing": 1, "angle": -36, "head": 30, "bands": (5, 4)},
    {"x": 86, "y": 50, "facing": -1, "angle": -36, "head": 30, "bands": (6, 7)},
    {"x": 28, "y": 75, "facing": 1, "angle": -52, "head": 40, "bands": (8, 10)},
    {"x": 100, "y": 82, "facing": -1, "angle": -52, "head": 40, "bands": (13, 14, 19)},
    {"x": 37.5, "y": 111.5, "facing": 1, "angle": -24, "head": 22, "bands": (15, 16, 20)},
]


def scene_canvas():
    return Canvas(COLS, ROWS, SCENE_X0, SCENE_Y0, SCENE_SCALE)


def point_in(x, y, ring):
    inside = False
    n = len(ring)
    for i in range(n):
        xi, yi = ring[i]
        xj, yj = ring[i - 1]
        if (yi > y) != (yj > y) and x < (xj - xi) * (y - yi) / (yj - yi) + xi:
            inside = not inside
    return inside


def seg_dist(px, py, ring):
    best = math.inf
    n = len(ring)
    for i in range(n):
        ax, ay = ring[i - 1]
        bx, by = ring[i]
        dx, dy = bx - ax, by - ay
        t = clamp(((px - ax) * dx + (py - ay) * dy) / ((dx * dx + dy * dy) or 1.0), 0.0, 1.0)
        best = min(best, math.hypot(px - ax - t * dx, py - ay - t * dy))
    return best


def row_span(ring, y):
    xs = []
    n = len(ring)
    for k in range(n):
        x0, y0 = ring[k]
        x1, y1 = ring[(k + 1) % n]
        if (y0 <= y < y1) or (y1 <= y < y0):
            xs.append(x0 + (y - y0) / (y1 - y0) * (x1 - x0))
    return sorted(xs)


def nest_profile(outer):
    profile = []
    for y in range(28, 124):
        xs = row_span(outer, y + 0.5)
        left = [x for x in xs if x < NEST_AXIS_X]
        right = [x for x in xs if x > NEST_AXIS_X]
        if left and right:
            profile.append((y + 0.5, left[-1], right[0]))
    return profile


def profile_at(profile, y):
    if y <= profile[0][0]:
        return profile[0][1], profile[0][2]
    for k in range(1, len(profile)):
        if y <= profile[k][0]:
            f = (y - profile[k - 1][0]) / (profile[k][0] - profile[k - 1][0])
            return (profile[k - 1][1] + (profile[k][1] - profile[k - 1][1]) * f,
                    profile[k - 1][2] + (profile[k][2] - profile[k - 1][2]) * f)
    return profile[-1][1], profile[-1][2]


def depth_at(profile, x, y):
    """Depth on a surface of revolution: 0 at the silhouette, 1 at the front."""
    left, right = profile_at(profile, y)
    u = (x - (left + right) / 2) / max(1.0, (right - left) / 2)
    return math.sqrt(max(0.0, 1.0 - u * u))


def binary_mask(rings, rule, ppu, x0, y0, w, h):
    pts = [[((x - x0) * ppu, (y - y0) * ppu) for x, y in ring] for ring in rings]
    mask = bytearray(w * h)
    for r, c0, c1 in scan(pts, rule, w, h):
        mask[r * w + c0:r * w + c1] = b"\x01" * (c1 - c0)
    return mask


def centerline(ring):
    """Centre line of a woven band, from geodesic distance level sets."""
    ppu = 8
    xs = [x for x, _ in ring]
    ys = [y for _, y in ring]
    x0, y0 = math.floor(min(xs)) - 1, math.floor(min(ys)) - 1
    w = (math.ceil(max(xs)) + 1 - x0) * ppu
    h = (math.ceil(max(ys)) + 1 - y0) * ppu
    mask = binary_mask([ring], "nonzero", ppu, x0, y0, w, h)
    cells = [i for i in range(w * h) if mask[i]]
    cx = sum(i % w for i in cells) / len(cells)
    cy = sum(i // w for i in cells) / len(cells)

    def geodesic(start):
        dist = [-1] * (w * h)
        dist[start] = 0
        queue = deque([start])
        while queue:
            i = queue.popleft()
            x = i % w
            for j in (i - 1 if x > 0 else -1, i + 1 if x < w - 1 else -1, i - w, i + w):
                if 0 <= j < w * h and mask[j] and dist[j] < 0:
                    dist[j] = dist[i] + 1
                    queue.append(j)
        return dist

    def r2(i):
        return (i % w - cx) ** 2 + (i // w - cy) ** 2

    core = geodesic(min(cells, key=lambda i: (r2(i), i)))
    tip = max((i for i in cells if core[i] >= 0), key=lambda i: (r2(i), -i))
    dist = geodesic(tip)
    step = 1.2 * ppu
    bins: dict[int, list[float]] = {}
    for i in cells:
        if dist[i] < 0:
            continue
        b = bins.setdefault(int(dist[i] // step), [0.0, 0.0, 0])
        b[0] += i % w
        b[1] += i // w
        b[2] += 1
    pts = [(b[0] / b[2] / ppu + x0, b[1] / b[2] / ppu + y0, b[2] / step / ppu)
           for _k, b in sorted(bins.items()) if b[2] > 4]
    out = []
    for k, p in enumerate(pts):
        if 0 < k < len(pts) - 1:
            a, c = pts[k - 1], pts[k + 1]
            p = ((a[0] + 2 * p[0] + c[0]) / 4, (a[1] + 2 * p[1] + c[1]) / 4, p[2])
        out.append(p)
    return [(x, y) for x, y, _ in out], [wd for _, _, wd in out]


def chamfer(mask, w, h):
    big = 1e9
    d = [big if v else 0.0 for v in mask]
    for y in range(h):
        for x in range(w):
            i = y * w + x
            if not d[i]:
                continue
            v = d[i]
            if x > 0:
                v = min(v, d[i - 1] + 1)
            if y > 0:
                v = min(v, d[i - w] + 1)
                if x > 0:
                    v = min(v, d[i - w - 1] + 1.414)
                if x < w - 1:
                    v = min(v, d[i - w + 1] + 1.414)
            d[i] = v
    for y in range(h - 1, -1, -1):
        for x in range(w - 1, -1, -1):
            i = y * w + x
            if not d[i]:
                continue
            v = d[i]
            if x < w - 1:
                v = min(v, d[i + 1] + 1)
            if y < h - 1:
                v = min(v, d[i + w] + 1)
                if x < w - 1:
                    v = min(v, d[i + w + 1] + 1.414)
                if x > 0:
                    v = min(v, d[i + w - 1] + 1.414)
            d[i] = v
    return d


def opening_ring(rings):
    """The dark opening of the nest, from an eroded flood fill of the mark ink."""
    ppu = 4
    w = h = 128 * ppu
    holes = [r for k, r in enumerate(rings) if k > 0 and k not in INNER_BIRD]
    ink = binary_mask([rings[OUTER]] + holes, "evenodd", ppu, 0, 0, w, h)
    dist = chamfer(ink, w, h)
    erode = 3.0 * ppu
    seen = bytearray(w * h)
    stack = [round(OPENING_CENTER[1] * ppu) * w + round(OPENING_CENTER[0] * ppu)]
    while stack:
        i = stack.pop()
        if seen[i] or dist[i] <= erode:
            continue
        seen[i] = 1
        x = i % w
        if x > 0:
            stack.append(i - 1)
        if x < w - 1:
            stack.append(i + 1)
        if i >= w:
            stack.append(i - w)
        if i < w * (h - 1):
            stack.append(i + w)
    grown = chamfer(bytearray(1 - v for v in seen), w, h)
    pts = []
    for k in range(120):
        c, s = cos_deg(3 * k), sin_deg(3 * k)
        r = 0.0
        while r < 40:
            x = round((OPENING_CENTER[0] + r * c) * ppu)
            y = round((OPENING_CENTER[1] + r * s) * ppu)
            if grown[y * w + x] > erode + 0.5 * ppu:
                break
            r += 0.125
        pts.append(r)
    # A median over neighbouring rays removes spikes where the flood leaks into a gap.
    radii = [sorted(pts[(k + j) % 120] for j in range(-6, 7))[6] for k in range(120)]
    return [(OPENING_CENTER[0] + r * cos_deg(3 * k), OPENING_CENTER[1] + r * sin_deg(3 * k))
            for k, r in enumerate(radii)]


def meridian_lines(profile, opening, phi):
    s = sin_deg(phi)
    lines, cur = [], []
    y = 29.0
    while y <= 122:
        left, right = profile_at(profile, y)
        x = (left + right) / 2 + ((right - left) / 2 - 2) * s
        if point_in(x, y, opening) or seg_dist(x, y, opening) < 2 or y > 121:
            if len(cur) > 2:
                lines.append(cur)
            cur = []
        else:
            cur.append((x, y))
        y += 1.5
    if len(cur) > 2:
        lines.append(cur)
    return lines


def project(line, x, y):
    """Position (0 to 1) of the point of a polyline nearest to (x, y), by arc length."""
    cum = [0.0]
    for k in range(1, len(line)):
        cum.append(cum[-1] + math.hypot(line[k][0] - line[k - 1][0], line[k][1] - line[k - 1][1]))
    best = (math.inf, 0.0)
    for k in range(len(line) - 1):
        (ax, ay), (bx, by) = line[k], line[k + 1]
        dx, dy = bx - ax, by - ay
        seg2 = dx * dx + dy * dy or 1.0
        t = clamp(((x - ax) * dx + (y - ay) * dy) / seg2, 0.0, 1.0)
        d = math.hypot(x - ax - t * dx, y - ay - t * dy)
        if d < best[0]:
            best = (d, (cum[k] + t * math.sqrt(seg2)) / (cum[-1] or 1.0))
    return best[1]


INK_MIN = 0.2  # least ink coverage that makes a nest sub-cell a braille dot
NEVER = math.inf


class Nest:
    """The static background and the nest, with a reveal threshold for each sub-cell.

    The nest is the ink of the mark: the outline and the lines between the
    woven bands. Each ink sub-cell belongs to the knot, to the rim, or to the
    nearest band, and it appears when the weaving reaches it.
    """

    def __init__(self, rings):
        cv = scene_canvas()
        self.canvas = cv
        outer = rings[OUTER]
        knot = rings[KNOT]
        self.profile = profile = nest_profile(outer)
        opening = opening_ring(rings)
        holes = [r for k, r in enumerate(rings) if k > 0 and k not in INNER_BIRD]

        def center(idx):
            return cv.to_units(idx % cv.w + 0.5, idx // cv.w + 0.5)

        def twig(x, y):
            return y < TWIG_Y and not (seg_dist(x, y, knot) < RIM * 0.75 and y > 9 and not point_in(x, y, knot))

        # Static layers: branch, twig, leaves.
        bg = Comp()
        bg.paint(cv.stroke(BRANCH, [w * SCENE_SCALE for w in BRANCH_WIDTH]), R["Branch"])
        bg.paint(cv.fill([outer] + holes, rule="evenodd", keep=twig), R["Branch"])
        for k in LEAVES:
            bg.paint(cv.fill([rings[k]]), R["Leaf"])
        self.background = bg

        # Weaving schedule: each band gets a share of the weft by its length.
        order = [(band, ti) for ti, trip in enumerate(TRIPS) for band in trip["bands"]]
        lines = {}
        for band, ti in order:
            line, _widths = centerline(rings[band])
            trip = TRIPS[ti]
            origin = min(rings[band], key=lambda q: ((q[0] - trip["x"]) ** 2 + (q[1] - trip["y"]) ** 2, q))
            if math.dist(line[-1], origin) < math.dist(line[0], origin):
                line = line[::-1]
            lines[band] = line
        weight = {band: sum(math.dist(l[k], l[k + 1]) for k in range(len(l) - 1)) for band, l in lines.items()}
        total = sum(weight.values())
        window = {}
        at = WARP_END
        self.trips = [[math.inf, -math.inf] for _ in TRIPS]
        for band, ti in order:
            end = at + (WEFT_END - WARP_END) * weight[band] / total
            window[band] = (at, end)
            self.trips[ti] = [min(self.trips[ti][0], at), max(self.trips[ti][1], end)]
            at = end

        def reveal(a, b, u):
            return a + (b - a) * min(1.0, u / 1.1)

        def nearest_band(x, y):
            return min(BANDS, key=lambda band: (seg_dist(x, y, rings[band]), band))

        def band_threshold(band, x, y):
            a, b = window[band]
            return reveal(a, b, project(lines[band], x, y))

        def depth_role(x, y):
            d = depth_at(profile, x, y)
            return R["Near"] if d > 0.8 else R["Mid"] if d > 0.45 else R["Far"]

        # Items: (sub-cell, coverage, show threshold, hide threshold, role), in painter's order.
        items = []
        cx = sum(x for x, _y in opening) / len(opening)
        cy = sum(y for _x, y in opening) / len(opening)
        reach = max(math.hypot(x - cx, y - cy) for x, y in opening)
        for idx, c in cv.fill([opening]).items():
            x, y = center(idx)
            show = WARP_END + (0.6 - WARP_END) * clamp(math.hypot(x - cx, y - cy) / reach, 0.0, 1.0)
            items.append((idx, c, show, NEVER, HOLLOW))

        span = (WARP_END - 0.05) / (len(MERIDIANS) + 1)
        for k, phi in enumerate(MERIDIANS):
            a, b = 0.05 + (k + 0.6) * span, 0.05 + (k + 2.4) * span
            for line in meridian_lines(profile, opening, phi):
                for idx, (c, _u) in cv.stroke(line, 0.55).items():
                    x, y = center(idx)
                    # The warp shows until the band over it is woven.
                    hide = band_threshold(nearest_band(x, y), x, y)
                    items.append((idx, c, reveal(a, b, clamp((y - 29) / 93, 0.0, 1.0)), hide, R["Warp"]))

        self.band_subs = []
        ink = cv.fill([outer] + holes, rule="evenodd",
                      keep=lambda x, y: not twig(x, y) and not point_in(x, y, opening))
        for idx, c in ink.items():
            if c < INK_MIN:
                continue
            x, y = center(idx)
            if y < 40 and seg_dist(x, y, knot) < RIM:
                items.append((idx, 1.0, reveal(0.0, 0.05, clamp((y - 12) / 26, 0.0, 1.0)), NEVER, R["Near"]))
            elif seg_dist(x, y, outer) < 2.2:
                items.append((idx, 1.0, reveal(0.05, 0.05 + span * 2.2, clamp((y - 26) / 97, 0.0, 1.0)),
                              NEVER, R["Rim"]))
            else:
                show = band_threshold(nearest_band(x, y), x, y)
                items.append((idx, 1.0, show, NEVER, depth_role(x, y)))
                self.band_subs.append((show, idx))
        self.items = items

    def comp_at(self, p):
        comp = self.background.copy()
        for idx, c, show, hide, role in self.items:
            if show <= p < hide:
                comp.paint({idx: c}, role)
        return comp

    def front_at(self, p):
        """Sub-cell of the newest visible band strand at progress p, or None."""
        shown = [(show, -idx) for show, idx in self.band_subs if show <= p]
        if not shown:
            return None
        idx = -max(shown)[1]
        return (idx % self.canvas.w, idx // self.canvas.w)


# ---------------------------------------------------------------------------
# The bird
# ---------------------------------------------------------------------------

HEAD_PARTS = {"head", "crown", "mask", "beak", "beakLower", "eye", "glint"}
WING_PARTS = {"wing", "coverts"}
FLIGHT_PARTS = {"wingOpen", "covertsOpen"}
BEAK_TIP = (19.2, -20.5)
NECK = (4.2, -17.4)
SHOULDER = (3.6, -16.0)
EYE = (10.1, -22.0)
PART_ROLE = {"tail": "Tail", "body": "Body", "belly": "Belly", "wing": "Wing", "coverts": "Coverts",
             "head": "Body", "crown": "Crown", "mask": "Mask", "beakLower": "BeakLower", "beak": "Beak",
             "wingOpen": "Wing", "covertsOpen": "Coverts"}
PERCHED_ORDER = ["tail", "body", "belly", "wing", "coverts", "head", "crown", "mask", "beakLower", "beak"]
FLYING_ORDER = ["tail", "body", "belly", "wingOpen", "covertsOpen", "head", "crown", "mask", "beakLower", "beak"]


def pose(**kw):
    base = {"x": 0.0, "y": 0.0, "facing": 1, "angle": 0.0, "head": 0.0, "tail": 0.0, "beak": 0.0,
            "blink": False, "fly": None, "fold": 0.0, "legs": True, "strand": None, "wave": 0.0,
            "scale": BIRD_SCALE}
    base.update(kw)
    return base


def bird_frame(p):
    return mat_mul(translate(p["x"], p["y"]),
                   mat_mul(scale(p["facing"] * p["scale"], p["scale"]), rotate(p["angle"])))


def head_frame(p):
    return about(NECK[0], NECK[1], rotate(p["head"]))


def part_matrix(part, p, base):
    m = IDENTITY
    if part in HEAD_PARTS:
        m = head_frame(p)
        if part == "beakLower":
            m = mat_mul(m, about(13, -19.8, rotate(16 * p["beak"])))
    elif part == "tail":
        m = about(-9.5, -9.5, rotate(p["tail"]))
    elif part in WING_PARTS:
        m = about(SHOULDER[0], SHOULDER[1], rotate(-p["fold"]))
    elif part in FLIGHT_PARTS:
        # Side view: -1 is the wing fully up, +1 fully down. The wing turns
        # about the shoulder and looks shorter near the middle of the stroke.
        w = p["fly"]
        lift = -w if abs(w) >= 0.3 else (-0.3 if w < 0 else 0.3)
        m = about(SHOULDER[0], SHOULDER[1], mat_mul(scale(1, lift), rotate(12)))
    return mat_mul(base, m)


def held_strand(p):
    if not p["strand"]:
        return None
    bx, by = apply(bird_frame(p), *apply(head_frame(p), *BEAK_TIP))
    pts = []
    for k in range(11):
        u = k / 10
        d = u * p["strand"]
        if p["fly"] is not None:
            pts.append((bx - p["facing"] * d * 0.55, by + d * 0.8 + math.sin(p["wave"] * 15 - u * 5) * u * 1.8))
        else:
            pts.append((bx - p["facing"] * (d * 0.42 - math.sin(p["wave"] * 2.7 + u * 2) * u * 1.1), by + d * 0.86))
    return pts


def paint_bird(cv, comp, bird, p):
    base = bird_frame(p)
    flying = p["fly"] is not None
    sub = cv.k / SCENE_SCALE  # widths scale with the canvas
    if flying:
        far = mat_mul(base, translate(-2.6, -1.2))
        q = dict(p, fly=clamp(p["fly"] + 0.2, -1.0, 1.0))
        comp.paint(cv.fill(bird["wingOpen"]["rings"], part_matrix("wingOpen", q, far)), R["FarWing"])
    if p["legs"]:
        for line in bird["legFar"]["rings"]:
            comp.paint(cv.stroke(line, 0.6 * sub, part_matrix("legFar", p, base)), R["FarLeg"])
    for part in FLYING_ORDER if flying else PERCHED_ORDER:
        comp.paint(cv.fill(bird[part]["rings"], part_matrix(part, p, base)), R[PART_ROLE[part]])
    if p["legs"]:
        for line in bird["legNear"]["rings"]:
            comp.paint(cv.stroke(line, 0.7 * sub, part_matrix("legNear", p, base)), R["Leg"])
    ex, ey = apply(mat_mul(base, head_frame(p)), *EYE)
    comp.paint(cv.point(ex, ey), R["Mask"] if p["blink"] else R["Glint"])
    strand = held_strand(p)
    if strand:
        comp.paint(cv.stroke(strand, 0.62 * sub), R["Glow"])


# ---------------------------------------------------------------------------
# Sprites
# ---------------------------------------------------------------------------

class Sprite:
    """Cells of one frame. `None` marks a transparent cell. (ox, oy): origin sub-cell."""

    def __init__(self, cells, ox, oy):
        self.cells, self.ox, self.oy = cells, ox, oy
        self.h, self.w = len(cells), len(cells[0])


def crop(cells, keep, ox, oy, keep_rows=False):
    rows = [y for y in range(len(cells)) if any(keep(x, y) for x in range(len(cells[0])))]
    cols = [x for x in range(len(cells[0])) if any(keep(x, y) for y in range(len(cells)))]
    if not rows:
        raise SystemExit("empty sprite")
    r0, r1 = (0, len(cells) - 1) if keep_rows else (rows[0], rows[-1])
    c0, c1 = cols[0], cols[-1]
    out = [[cells[y][x] if keep(x, y) else None for x in range(c0, c1 + 1)] for y in range(r0, r1 + 1)]
    return Sprite(out, ox - 2 * c0, oy - 4 * r0)


def free_sprite(bird, p, phase):
    """Render a bird with its origin on a sub-cell corner, on a clear background.

    phase 0 puts the origin on a cell boundary row; phase 1 moves it 2 sub-cells
    (half a row) down inside the cell.
    """
    ox, oy = 40, 36 + 2 * phase
    cv = Canvas(40, 14, -ox / SCENE_SCALE, -oy / SCENE_SCALE, SCENE_SCALE)
    comp = Comp()
    paint_bird(cv, comp, bird, p)
    cells = quantize(comp, cv)
    return crop(cells, lambda x, y: cells[y][x] != BLANK, ox, oy)


def snap_station(st):
    sx = round((st["x"] - SCENE_X0) * SCENE_SCALE)
    sy = round((st["y"] - SCENE_Y0) * SCENE_SCALE)
    return sx, sy, SCENE_X0 + sx / SCENE_SCALE, SCENE_Y0 + sy / SCENE_SCALE


def baked_sprite(bird, base_comp, base_cells, p, sx, sy):
    """Render a bird over the scene at a fixed station; keep only changed cells."""
    cv = scene_canvas()
    comp = base_comp.copy()
    paint_bird(cv, comp, bird, p)
    cells = quantize(comp, cv)
    return crop(cells, lambda x, y: cells[y][x] != base_cells[y][x], sx, sy)


TINY_SCALE = 0.32  # sub-cells per bird unit: the bird fills 2 rows
TINY_TILT = 10  # degrees forward, so that the bird uses the lane width
TINY_TAIL = 8
TINY_LIFT = 1.6  # units between the toes and the bottom of the lane


def tiny_sprite(bird, phase, **kw):
    ox, oy = 12 + phase, 8
    cv = Canvas(14, 2, -ox / TINY_SCALE, -oy / TINY_SCALE, TINY_SCALE)
    comp = Comp()
    kw = dict(kw, angle=kw.get("angle", 0) + TINY_TILT, tail=kw.get("tail", 0) + TINY_TAIL)
    paint_bird(cv, comp, bird, pose(scale=1.0, y=-TINY_LIFT, **kw))
    cells = quantize(comp, cv)
    return crop(cells, lambda x, y: cells[y][x] != BLANK, ox, oy, keep_rows=True)


def loose_sprite(age):
    """The loose strand that drops from the weave front after a failure."""
    swing = 0.55 * math.exp(-age * 5) * math.cos(age * 13)
    grown = 15 * smooth(clamp(age / 0.18, 0.0, 1.0))
    pts = [(math.sin(swing) * (k / 10) * grown + math.sin(k / 10 * 3) * 1.2,
            math.cos(swing) * (k / 10) * grown) for k in range(11)]
    ox, oy = 10, 4
    cv = Canvas(10, 4, -ox / SCENE_SCALE, -oy / SCENE_SCALE, SCENE_SCALE)
    comp = Comp()
    comp.paint(cv.stroke(pts, 1.05), R["Fail"])
    cells = quantize(comp, cv)
    return crop(cells, lambda x, y: cells[y][x] != BLANK, ox, oy)


WING_PHASES = (-1.0, -0.35, 0.35, 1.0)  # up to down


def build(rings, bird):
    nest = Nest(rings)
    cv = nest.canvas
    art = {}
    background = quantize(nest.background, cv)
    art["scene"] = Sprite(background, 0, 0)

    # Nest stages as a change log against the background.
    steps = []
    fronts = []
    prev = background
    stage_cells = []
    for s in range(NEST_STAGES + 1):
        p = s / NEST_STAGES
        cells = quantize(nest.comp_at(p), cv)
        stage_cells.append(cells)
        for y in range(ROWS):
            for x in range(COLS):
                if cells[y][x] != prev[y][x]:
                    steps.append((s, x, y) + cells[y][x])
        prev = cells
        fronts.append(nest.front_at(p))
    art["steps"] = steps
    art["fronts"] = [f if f else (0, 0) for f in fronts]
    to_stage = [(math.ceil(a * NEST_STAGES), min(NEST_STAGES, math.ceil(b * NEST_STAGES))) for a, b in nest.trips]
    art["trip_stages"] = [(0, math.ceil(WARP_END * NEST_STAGES))] + to_stage
    art["stage_cells"] = stage_cells

    # Perch on the branch, over the static background.
    sx, sy, x, y = snap_station(PERCH)
    rest = dict(x=x, y=y, facing=PERCH["facing"], angle=PERCH["angle"], head=PERCH["head"], fold=8)
    bg_comp, bg_cells = nest.background, background
    art["perch"] = {
        "x": sx, "y": sy,
        "rest": baked_sprite(bird, bg_comp, bg_cells, pose(**rest), sx, sy),
        "bob": baked_sprite(bird, bg_comp, bg_cells, pose(**dict(rest, head=10, tail=3)), sx, sy),
        "blink": baked_sprite(bird, bg_comp, bg_cells, pose(**dict(rest, blink=True)), sx, sy),
        "proud": baked_sprite(bird, bg_comp, bg_cells, pose(**dict(rest, head=-12, angle=-8, tail=6)), sx, sy),
        "proud_blink": baked_sprite(bird, bg_comp, bg_cells,
                                    pose(**dict(rest, head=-12, angle=-8, tail=6, blink=True)), sx, sy),
    }

    # Weaving stations: the anchor at the knot, then one station for each trip.
    stations = []
    for k, st in enumerate([ANCHOR] + TRIPS):
        first, _last = art["trip_stages"][k]
        comp = nest.comp_at(first / NEST_STAGES)
        cells = stage_cells[first]
        sx, sy, x, y = snap_station(st)
        strand = 7.0 if k == 0 else 9.0
        rest = dict(x=x, y=y, facing=st["facing"], angle=st["angle"], head=st["head"], strand=strand, wave=0.3)

        def dip(pulse, rest=rest):
            return pose(**dict(rest, head=rest["head"] + 18 * pulse, beak=clamp(pulse * 2 - 1, 0.0, 1.0),
                               tail=-10 * pulse, angle=rest["angle"] + 4 * pulse, wave=0.3 + pulse))

        stations.append({
            "x": sx, "y": sy, "facing": st["facing"],
            "rest": baked_sprite(bird, comp, cells, pose(**rest), sx, sy),
            "dip": [baked_sprite(bird, comp, cells, dip(0.5), sx, sy),
                    baked_sprite(bird, comp, cells, dip(1.0), sx, sy)],
            "alarm": baked_sprite(bird, comp, cells,
                                  pose(**dict(rest, head=rest["head"] - 34, tail=4, strand=None)), sx, sy),
        })
    art["stations"] = stations

    # Flight frames. The bird carries a strand between stations, in both
    # directions. It flies with no strand only back to the perch, which is
    # to the left of every station.
    flight = {}
    for facing, carry in ((1, True), (-1, True), (-1, False)):
        key = ("fly_right" if facing > 0 else "fly_left") + ("_carry" if carry else "")
        flight[key] = [[free_sprite(bird, pose(facing=facing, angle=10, tail=8, fly=w, legs=False,
                                               strand=14.0 if carry else None, wave=0.1 * k), phase)
                        for k, w in enumerate(WING_PHASES)] for phase in (0, 1)]
    art["flight"] = flight

    # The tiny bird for the 2-row lane, with two horizontal phases.
    tiny = {}
    for name, kw in (
        ("stand", {}),
        ("blink", {"blink": True}),
        ("dip", {"head": 24, "beak": 1.0, "tail": -8}),
        ("hop_up", {"fly": -1.0, "legs": False}),
        ("hop_down", {"fly": 0.6, "legs": False}),
        ("proud", {"head": -14, "fold": 8}),
        ("alarm", {"head": -30}),
    ):
        tiny[name] = [tiny_sprite(bird, phase, **kw) for phase in (0, 1)]
    art["tiny"] = tiny
    art["loose"] = [loose_sprite(age) for age in (0.12, 0.3, 0.8)]
    return art


# ---------------------------------------------------------------------------
# Rust output
# ---------------------------------------------------------------------------

def rust_str(s: str) -> str:
    return '"' + s.replace("\\", "\\\\").replace('"', '\\"') + '"'


def sprite_strings(sp: Sprite):
    glyphs, fg, bg = [], [], []
    for row in sp.cells:
        g, f, b = "", "", ""
        for cell in row:
            if cell is None:
                g, f, b = g + " ", f + " ", b + " "
            else:
                g, f, b = g + cell[0], f + CODE[cell[1]], b + CODE[cell[2]]
        glyphs.append(g)
        fg.append(f)
        bg.append(b)
    return glyphs, fg, bg


# The data tables keep one sprite row on each source line, so rustfmt skips them.
SKIP = "#[rustfmt::skip]"


def emit_sprite(sp: Sprite, indent: str) -> list[str]:
    glyphs, fg, bg = sprite_strings(sp)
    i1 = indent + "    "
    i2 = i1 + "    "
    out = [f"{indent}Sprite {{", f"{i1}w: {sp.w}, h: {sp.h}, ox: {sp.ox}, oy: {sp.oy},"]
    for name, rows in (("glyphs", glyphs), ("fg", fg), ("bg", bg)):
        if len(rows) == 1:
            out.append(f"{i1}{name}: {rust_str(rows[0])},")
        else:
            out.append(f"{i1}{name}: concat!(")
            out.extend(f"{i2}{rust_str(r)}," for r in rows)
            out.append(f"{i1}),")
    out.append(f"{indent}}}")
    return out


def emit_sprite_item(name: str, doc: str, sp: Sprite) -> list[str]:
    lines = emit_sprite(sp, "")
    lines[0] = f"{SKIP}\npub(crate) static {name}: Sprite = Sprite {{"
    lines[-1] = "};"
    return [f"/// {doc}"] + lines + [""]


def emit_sprite_array(name: str, doc: str, sprites: list, kind="Sprite") -> list[str]:
    out = [f"/// {doc}", SKIP, f"pub(crate) static {name}: [{kind}; {len(sprites)}] = ["]
    for sp in sprites:
        lines = emit_sprite(sp, "    ")
        lines[-1] += ","
        out.extend(lines)
    out += ["];", ""]
    return out


HEADER = """\
// SPDX-License-Identifier: MIT OR Apache-2.0
// @generated by tools/gen/gen_motion_art.py from assets/brand/wefti-mark-light.svg
// and tools/gen/weaver-bird.svg.
// Do not hand-edit; re-run `python3 tools/gen/gen_motion_art.py`.

//! Weaver-bird art for the live output of the native `wefti` commands.
//!
//! # Grid
//!
//! The art uses glyphs of 1-cell width only: the space, block elements
//! (`▘▝▀▖▌▞▛▗▚▐▜▄▙▟█▂▆`), and braille (U+2800 to U+28FF). One cell holds
//! 2 x 4 sub-cells. A sub-cell position `(x, y)` counts half columns to the
//! right and quarter rows down from the top-left corner of the scene.
//!
//! # Sprites
//!
//! A [`Sprite`] holds `w * h` cells in row order. Each of `glyphs`, `fg`, and
//! `bg` has one entry for each cell. `fg` and `bg` hold one role code for each
//! cell (see [`Role::from_code`]). The code `b' '` marks a transparent cell:
//! keep the cell under it. Print the glyph in the `fg` colour on the `bg`
//! colour. [`Role::Clear`] means the terminal default background.
//!
//! Each sprite has an origin at sub-cell `(ox, oy)` from its top-left corner.
//! To put the origin at scene sub-cell `(x, y)`, draw the top-left cell at
//! column `(x - ox) / 2` and row `(y - oy) / 4`. Both divisions must be exact.
//! The origin of a bird is the point where its toes grip the perch.
//!
//! # Layers
//!
//! 1. [`SCENE`]: the static branch, twig, and leaves, 38 x 13 cells.
//! 2. [`NEST_STEPS`]: the woven nest. For stage `s`, apply each step with
//!    `step.stage <= s` in array order. Each step replaces one scene cell.
//!    For a glow on the weave front, draw the steps of the newest stages in
//!    [`Role::Glow`].
//! 3. The bird. Draw it last. A station sprite ([`PERCH`], [`STATIONS`])
//!    already holds the scene under it, so draw it only at its own station.
//!    A flight sprite ([`FLY_RIGHT_CARRY`], [`FLY_LEFT_CARRY`], [`FLY_LEFT`])
//!    has transparent cells around the bird, so it can move anywhere.
//!
//! # Choreography
//!
//! Stage `s` shows progress `s / NEST_STAGES`. [`STATIONS`] gives, for each
//! station, the stages that the bird weaves there. Between two stations, fly
//! the bird along an arc from one station origin to the next. Pick the flight
//! table by direction, and pick the phase whose `oy` fits the origin row.
//! After the last station, fly back to [`PERCH`] with [`FLY_LEFT`]. After a
//! failure, show the `alarm` sprite of the current station, and hang a
//! [`LOOSE`] strand from [`NEST_FRONT`] at the failed stage."""


def emit(art) -> str:
    lines = [HEADER, ""]
    # Role enum.
    lines += [
        "/// Colour role of a cell. The renderer maps each role to a theme colour.",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
        "#[repr(u8)]",
        "pub(crate) enum Role {",
    ]
    for name, code, _thin, _recipe, _ansi, doc in ROLES:
        lines.append(f"    /// {doc} Code `{code}`.")
        lines.append(f"    {name},")
    lines.append("}")
    lines.append("")
    lines += ["impl Role {",
              "    /// Decodes a role code of a sprite string. Returns `None` for the",
              "    /// transparent code `b' '` and for an unknown code.",
              "    pub(crate) const fn from_code(code: u8) -> Option<Self> {",
              "        match code {"]
    for name, code, *_rest in ROLES:
        lines.append(f"            b'{code}' => Some(Self::{name}),")
    lines += ["            _ => None,", "        }", "    }", ""]
    for theme in ("dark", "light"):
        lines += [f"    /// 24-bit colour of the role in the {theme} theme, mixed from the brand tokens.",
                  f"    pub(crate) const fn {theme}(self) -> [u8; 3] {{",
                  "        match self {"]
        for k, (name, *_rest) in enumerate(ROLES):
            r, g, b = RGB[theme][k]
            lines.append(f"            Self::{name} => [{r}, {g}, {b}],")
        lines += ["        }", "    }", ""]
    lines += ["    /// Index of the nearest of the 16 ANSI colours. `None` means no colour.",
              "    pub(crate) const fn ansi16(self) -> Option<u8> {",
              "        match self {"]
    for name, _code, _thin, _recipe, ansi, _doc in ROLES:
        lines.append(f"            Self::{name} => {'None' if ansi is None else f'Some({ansi})'},")
    lines += ["        }", "    }", "}", ""]

    lines += [
        "/// Cells of one frame. See the module documentation.",
        "#[derive(Clone, Copy, Debug)]",
        "pub(crate) struct Sprite {",
        "    /// Width in cells.",
        "    pub(crate) w: u8,",
        "    /// Height in cells.",
        "    pub(crate) h: u8,",
        "    /// Origin column, in sub-cells (2 for each cell) from the left edge.",
        "    pub(crate) ox: u8,",
        "    /// Origin row, in sub-cells (4 for each cell) from the top edge.",
        "    pub(crate) oy: u8,",
        "    /// `w * h` glyphs in row order.",
        "    pub(crate) glyphs: &'static str,",
        "    /// `w * h` foreground role codes in row order.",
        "    pub(crate) fg: &'static str,",
        "    /// `w * h` background role codes in row order.",
        "    pub(crate) bg: &'static str,",
        "}",
        "",
        "/// One change of one scene cell during the nest weaving.",
        "#[derive(Clone, Copy, Debug)]",
        "pub(crate) struct NestStep {",
        "    /// First stage that shows this cell.",
        "    pub(crate) stage: u8,",
        "    /// Scene column.",
        "    pub(crate) col: u8,",
        "    /// Scene row.",
        "    pub(crate) row: u8,",
        "    /// Glyph of the cell.",
        "    pub(crate) glyph: char,",
        "    /// Foreground role.",
        "    pub(crate) fg: Role,",
        "    /// Background role.",
        "    pub(crate) bg: Role,",
        "}",
        "",
        "const fn step(stage: u8, col: u8, row: u8, glyph: char, fg: Role, bg: Role) -> NestStep {",
        "    NestStep {",
        "        stage,",
        "        col,",
        "        row,",
        "        glyph,",
        "        fg,",
        "        bg,",
        "    }",
        "}",
        "",
        "/// The perch on the branch, where the bird starts the finale.",
        "#[derive(Clone, Copy, Debug)]",
        "pub(crate) struct Perch {",
        "    /// Origin column of the bird, in scene sub-cells.",
        "    pub(crate) x: u8,",
        "    /// Origin row of the bird, in scene sub-cells.",
        "    pub(crate) y: u8,",
        "    /// The bird stands with folded wings.",
        "    pub(crate) rest: Sprite,",
        "    /// The bird lowers its head a little, for an idle bob.",
        "    pub(crate) bob: Sprite,",
        "    /// `rest` with the eye closed.",
        "    pub(crate) blink: Sprite,",
        "    /// The bird lifts its head: the success pose.",
        "    pub(crate) proud: Sprite,",
        "    /// `proud` with the eye closed.",
        "    pub(crate) proud_blink: Sprite,",
        "}",
        "",
        "/// A place on the nest where the bird weaves.",
        "#[derive(Clone, Copy, Debug)]",
        "pub(crate) struct Station {",
        "    /// Origin column of the bird, in scene sub-cells.",
        "    pub(crate) x: u8,",
        "    /// Origin row of the bird, in scene sub-cells.",
        "    pub(crate) y: u8,",
        "    /// `true` when the bird faces right.",
        "    pub(crate) faces_right: bool,",
        "    /// First nest stage that the bird weaves here.",
        "    pub(crate) first_stage: u8,",
        "    /// First nest stage after the work here.",
        "    pub(crate) end_stage: u8,",
        "    /// The bird holds a strand in its beak.",
        "    pub(crate) rest: Sprite,",
        "    /// Head dip: half down, then fully down with the beak open.",
        "    pub(crate) dip: [Sprite; 2],",
        "    /// The bird pulls its head back with no strand: the failure pose.",
        "    pub(crate) alarm: Sprite,",
        "}",
        "",
        "/// The tiny bird of the 2-row lane, in two horizontal phases.",
        "///",
        "/// Index 0 has its origin on a cell edge. Index 1 has its origin half a",
        "/// cell to the right. Each sprite is 2 rows high, with `oy` at the bottom.",
        "#[derive(Clone, Copy, Debug)]",
        "pub(crate) struct Tiny {",
        "    /// The bird stands.",
        "    pub(crate) stand: [Sprite; 2],",
        "    /// `stand` with the eye closed.",
        "    pub(crate) blink: [Sprite; 2],",
        "    /// Head dip with the beak open, for a finished job.",
        "    pub(crate) dip: [Sprite; 2],",
        "    /// Hop with the wings up.",
        "    pub(crate) hop_up: [Sprite; 2],",
        "    /// Hop with the wings down.",
        "    pub(crate) hop_down: [Sprite; 2],",
        "    /// Head up with folded wings: the success pose.",
        "    pub(crate) proud: [Sprite; 2],",
        "    /// Head tilted back: the failure pose.",
        "    pub(crate) alarm: [Sprite; 2],",
        "}",
        "",
        "/// Scene width in cells.",
        f"pub(crate) const SCENE_COLS: u8 = {COLS};",
        "/// Scene height in cells.",
        f"pub(crate) const SCENE_ROWS: u8 = {ROWS};",
        "/// Number of the last nest stage. Stage `s` shows progress `s / NEST_STAGES`.",
        f"pub(crate) const NEST_STAGES: u8 = {NEST_STAGES};",
        "",
    ]
    lines += emit_sprite_item("SCENE", "The static scene: branch, twig, and leaves.", art["scene"])

    lines += [f"/// The nest weaving, {len(art['steps'])} cell changes in stage order.",
              SKIP, f"pub(crate) static NEST_STEPS: [NestStep; {len(art['steps'])}] = ["]
    for s, x, y, glyph, fg, bg in art["steps"]:
        lines.append(f"    step({s}, {x}, {y}, '{glyph}', Role::{ROLES[fg][0]}, Role::{ROLES[bg][0]}),")
    lines += ["];", ""]

    lines += ["/// Sub-cell `(x, y)` of the weave front at each stage, for the glow and",
              "/// for the loose strand after a failure.",
              SKIP, f"pub(crate) static NEST_FRONT: [(u8, u8); {len(art['fronts'])}] = ["]
    lines += [f"    ({x}, {y})," for x, y in art["fronts"]]
    lines += ["];", ""]

    pr = art["perch"]
    lines += ["/// The perch on the branch.", SKIP, "pub(crate) static PERCH: Perch = Perch {",
              f"    x: {pr['x']},", f"    y: {pr['y']},"]
    for key in ("rest", "bob", "blink", "proud", "proud_blink"):
        sl = emit_sprite(pr[key], "    ")
        sl[0] = f"    {key}: Sprite {{"
        sl[-1] += ","
        lines += sl
    lines += ["};", ""]

    lines += ["/// The anchor at the knot (index 0), then one station for each weaving trip.",
              SKIP, f"pub(crate) static STATIONS: [Station; {len(art['stations'])}] = ["]
    for k, st in enumerate(art["stations"]):
        first, end = art["trip_stages"][k]
        lines += ["    Station {", f"        x: {st['x']},", f"        y: {st['y']},",
                  f"        faces_right: {'true' if st['facing'] > 0 else 'false'},",
                  f"        first_stage: {first},", f"        end_stage: {end},"]
        sl = emit_sprite(st["rest"], "        ")
        sl[0] = "        rest: Sprite {"
        sl[-1] += ","
        lines += sl
        lines.append("        dip: [")
        for sp in st["dip"]:
            sl = emit_sprite(sp, "            ")
            sl[-1] += ","
            lines += sl
        lines.append("        ],")
        sl = emit_sprite(st["alarm"], "        ")
        sl[0] = "        alarm: Sprite {"
        sl[-1] += ","
        lines += sl
        lines.append("    },")
    lines += ["];", ""]

    docs = {
        "fly_right_carry": "Flight to the right with a strand in the beak",
        "fly_left": "Flight to the left with no strand",
        "fly_left_carry": "Flight to the left with a strand in the beak",
    }
    for key, sets in art["flight"].items():
        lines += [f"/// {docs[key]}.",
                  "///",
                  "/// Index `[phase][wing]`. Phase 0 has `oy % 4 == 0`, phase 1 has `oy % 4 == 2`.",
                  "/// Wing 0 is up and wing 3 is down. Loop the wings in the order 0, 1, 2, 3, 2, 1.",
                  SKIP, f"pub(crate) static {key.upper()}: [[Sprite; 4]; 2] = ["]
        for phase_set in sets:
            lines.append("    [")
            for sp in phase_set:
                sl = emit_sprite(sp, "        ")
                sl[-1] += ","
                lines += sl
            lines.append("    ],")
        lines += ["];", ""]

    lines += ["/// The tiny bird for the 2-row lane above a progress rail.",
              SKIP, "pub(crate) static TINY: Tiny = Tiny {"]
    for key, pair in art["tiny"].items():
        lines.append(f"    {key}: [")
        for sp in pair:
            sl = emit_sprite(sp, "        ")
            sl[-1] += ","
            lines += sl
        lines.append("    ],")
    lines += ["};", ""]

    lines += emit_sprite_array(
        "LOOSE",
        "The loose strand after a failure: drop, swing, rest. The origin is the attachment point.",
        art["loose"])
    while lines[-1] == "":
        lines.pop()
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------------------
# Preview: ANSI text and a PNG contact sheet
# ---------------------------------------------------------------------------

def overlay(base, sp: Sprite, x, y):
    """Draw sprite `sp` with its origin at scene sub-cell (x, y)."""
    out = [list(row) for row in base]
    col, row = (x - sp.ox) // 2, (y - sp.oy) // 4
    for dy, line in enumerate(sp.cells):
        for dx, cell in enumerate(line):
            if cell is not None and 0 <= row + dy < len(out) and 0 <= col + dx < len(out[0]):
                out[row + dy][col + dx] = cell
    return out


def ansi(cells, theme) -> str:
    lines = []
    for row in cells:
        s = ""
        for glyph, fg, bg in row:
            f = RGB[theme][fg]
            b = RGB[theme][bg]
            s += f"\x1b[38;2;{f[0]};{f[1]};{f[2]}m\x1b[48;2;{b[0]};{b[1]};{b[2]}m{glyph}"
        lines.append(s + "\x1b[0m")
    return "\n".join(lines) + "\n"


def write_png(path: Path, width, height, pixels: bytearray):
    raw = b"".join(b"\x00" + bytes(pixels[y * width * 3:(y + 1) * width * 3]) for y in range(height))

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)

    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")
    path.write_bytes(png)


def draw_cells(px, width, ox, oy, cells, theme, cw=10, ch=20):
    def rect(x0, y0, x1, y1, rgb):
        for yy in range(max(0, y0), y1):
            base = (yy * width + x0) * 3
            for xx in range(x1 - x0):
                px[base + 3 * xx:base + 3 * xx + 3] = bytes(rgb)

    for cy, row in enumerate(cells):
        for cx, (glyph, fg, bg) in enumerate(row):
            x0, y0 = ox + cx * cw, oy + cy * ch
            rect(x0, y0, x0 + cw, y0 + ch, RGB[theme][bg])
            code = ord(glyph)
            if 0x2800 <= code <= 0x28FF:
                bits = code - 0x2800
                for (sx, sy), bit in BRAILLE_BIT.items():
                    if bits & bit:
                        cx0 = x0 + (2 * sx + 1) * cw // 4 - 1
                        cy0 = y0 + (2 * sy + 1) * ch // 8 - 1
                        rect(cx0, cy0, cx0 + 3, cy0 + 3, RGB[theme][fg])
            elif glyph in BLOCK_MASK:
                mask = BLOCK_MASK[glyph]
                for k in range(8):
                    if mask & (1 << k):
                        sx, sy = k % 2, k // 2
                        rect(x0 + sx * cw // 2, y0 + sy * ch // 4, x0 + (sx + 1) * cw // 2, y0 + (sy + 1) * ch // 4,
                             RGB[theme][fg])


def sheet(path: Path, panels, theme, per_row):
    """Draw panels (cell grids) in a grid, each on its own scene-sized tile."""
    cw, ch, pad = 10, 20, 20
    tw = max(len(p[0]) for p in panels) * cw
    th = max(len(p) for p in panels) * ch
    n_rows = (len(panels) + per_row - 1) // per_row
    width = per_row * (tw + pad) + pad
    height = n_rows * (th + pad) + pad
    frame = mix(RGB[theme][CLEAR], RGB[theme][R["Near"]], 0.12)
    px = bytearray(bytes(frame) * (width * height))
    for k, cells in enumerate(panels):
        x0 = pad + (k % per_row) * (tw + pad)
        y0 = pad + (k // per_row) * (th + pad)
        for yy in range(y0, y0 + th):
            px[(yy * width + x0) * 3:(yy * width + x0 + tw) * 3] = bytes(RGB[theme][CLEAR]) * tw
        draw_cells(px, width, x0, y0, cells, theme, cw, ch)
    write_png(path, width, height, px)


def preview_frames(art):
    """Key frames of the rich scene: (label, cells)."""
    frames = []
    stages = art["stage_cells"]
    perch = art["perch"]
    frames.append(("perch-0", overlay(stages[0], perch["rest"], perch["x"], perch["y"])))
    for k, st in enumerate(art["stations"]):
        first, end = art["trip_stages"][k]
        mid = (first + end) // 2
        frames.append((f"station{k}-rest", overlay(stages[mid], st["rest"], st["x"], st["y"])))
        frames.append((f"station{k}-dip", overlay(stages[mid], st["dip"][1], st["x"], st["y"])))
    fly = art["flight"]["fly_right_carry"]
    for wing in range(4):
        frames.append((f"fly-carry-{wing}", overlay(stages[12], fly[0][wing], 60 - 2 * wing, 20)))
    st = art["stations"][3]
    frames.append(("alarm", overlay(stages[30], st["alarm"], st["x"], st["y"])))
    frames.append(("proud", overlay(stages[NEST_STAGES], perch["proud"], perch["x"], perch["y"])))
    return frames


def preview(art, out_dir: Path):
    out_dir.mkdir(parents=True, exist_ok=True)
    frames = preview_frames(art)
    stage_panels = [art["stage_cells"][s] for s in range(0, NEST_STAGES + 1, 4)]
    sprites = []
    for key in ("rest", "bob", "blink", "proud", "proud_blink"):
        sprites.append(art["perch"][key])
    for st in art["stations"]:
        sprites += [st["rest"], st["dip"][0], st["dip"][1], st["alarm"]]
    for sets in art["flight"].values():
        sprites += sets[0] + sets[1]
    tiny = [sp for pair in art["tiny"].values() for sp in pair]
    for theme in ("dark", "light"):
        sheet(out_dir / f"scene-{theme}.png", [cells for _l, cells in frames], theme, 3)
        sheet(out_dir / f"nest-stages-{theme}.png", stage_panels, theme, 4)
        tiles = []
        for sp in sprites:
            tiles.append([[c if c is not None else BLANK for c in row] for row in sp.cells])
        sheet(out_dir / f"sprites-{theme}.png", tiles, theme, 8)
        tiles = [[[c if c is not None else BLANK for c in row] for row in sp.cells] for sp in tiny + art["loose"]]
        sheet(out_dir / f"tiny-{theme}.png", tiles, theme, 8)
        with open(out_dir / f"frames-{theme}.ans", "w", encoding="utf-8") as f:
            for label, cells in frames:
                f.write(f"{label}\n")
                f.write(ansi(cells, theme))
            for name, pair in art["tiny"].items():
                f.write(f"tiny {name}\n")
                f.write(ansi([[c if c is not None else BLANK for c in row] for row in pair[0].cells], theme))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--check", action="store_true", help="Fail if the Rust file is not up to date.")
    parser.add_argument("--preview", type=Path, help="Write PNG contact sheets and ANSI samples to this directory.")
    parser.add_argument("--output", type=Path, default=OUT, help="Path of the Rust file.")
    args = parser.parse_args()

    rings = load_mark(MARK_SVG.read_text(encoding="utf-8"))
    bird = load_bird(BIRD_SVG.read_text(encoding="utf-8"))
    art = build(rings, bird)
    text = emit(art)
    if args.check:
        current = args.output.read_text(encoding="utf-8") if args.output.exists() else ""
        if current != text:
            print(f"{args.output} is out of date. Run python3 tools/gen/gen_motion_art.py.", file=sys.stderr)
            return 1
    else:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(text, encoding="utf-8")
    if args.preview:
        preview(art, args.preview)
    return 0


if __name__ == "__main__":
    sys.exit(main())
