#!/usr/bin/env python3
"""Draws the charts of the README, for light and dark pages: python3 docs/img/figures.py"""
from pathlib import Path

HERE = Path(__file__).parent
THEMES = {
    "light": dict(ink="#191919", soft="#5f6670", line="#d9dde2", hdd="#257de0", first="#00b894", then="#f2a600"),
    "dark": dict(ink="#e6e9ee", soft="#9aa3ae", line="#333a44", hdd="#338ced", first="#00a888", then="#d28e05"),
}
FONT = "font-family=\"'Segoe UI', Helvetica, Arial, sans-serif\""
SERIES = [("hdd", "Hard drive alone"), ("first", "First time with TyreWarmer"), ("then", "From the second time on")]

# Seconds, medians. The conditions are in docs/measurements.md.
LOADS = [
    ("BeamNG.drive", "from the desktop to the car, on a map", (86.7, 89.7, 52.8)),
    ("F1 24", "a track, from the menu to the wheel", (41.6, 42.8, 16.5)),
]
READS = [
    ("Assetto Corsa", (23.1, 14.5, 5.2)),
    ("BeamNG.drive", (28.0, 16.1, 7.0)),
    ("City Car Driving", (27.5, 16.8, 8.2)),
    ("DiRT Rally", (15.2, 10.3, 4.2)),
    ("Euro Truck Simulator 2", (19.4, 9.9, 4.4)),
]


def bar(x, y, w, h, color):
    """Square where it starts, round where it ends."""
    r = min(4, w / 2)
    return f'<path d="M{x} {y}h{w - r:.1f}a{r} {r} 0 0 1 {r} {r}v{h - 2 * r}a{r} {r} 0 0 1 -{r} {r}h-{w - r:.1f}z" fill="{color}"/>'


def text(x, y, s, size, color, weight=400, anchor="start"):
    return f'<text x="{x}" y="{y}" font-size="{size}" font-weight="{weight}" fill="{color}" text-anchor="{anchor}" {FONT}>{s}</text>'


def legend(t, x, y):
    out = []
    for key, name in SERIES:
        out += [f'<rect x="{x}" y="{y - 11}" width="12" height="12" rx="3" fill="{t[key]}"/>', text(x + 18, y, name, 14, t["soft"])]
        x += 34 + 7.4 * len(name)
    return out


def chart(name, title, rows, left, thick, gap, t, theme):
    """Horizontal bars, three for each row, that start from the same line."""
    width, top, right = 860, 84, 70
    most = max(max(v) for _, _, v in rows)
    group = 3 * thick + 2 * 2
    height = top + len(rows) * (group + gap) - gap + 20
    out = [text(0, 20, title, 18, t["ink"], 600), *legend(t, 0, 52)]
    out.append(f'<path d="M{left} {top - 8}V{height - 12}" stroke="{t["line"]}"/>')
    y = top
    for label, note, values in rows:
        middle = y + group / 2
        out.append(text(left - 14, middle + (5 if not note else -3), label, 15, t["ink"], 600, "end"))
        if note:
            out.append(text(left - 14, middle + 16, note, 13, t["soft"], 400, "end"))
        for (key, _), v in zip(SERIES, values):
            w = v / most * (width - left - right)
            out += [bar(left, y, w, thick, t[key]), text(round(left + w + 8, 1), y + thick / 2 + 5, f"{v:.1f} s", 14, t["ink"], 600 if key == "then" else 400)]
            y += thick + 2
        y += gap - 2
    said = "; ".join(f"{label}: " + ", ".join(f"{n[0].lower() + n[1:]} {v:.1f} seconds" for (_, n), v in zip(SERIES, values)) for label, _, values in rows)
    svg = f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" role="img" aria-label="{title}. {said}">' + "".join(out) + "</svg>\n"
    (HERE / f"{name}-{theme}.svg").write_text(svg, encoding="utf-8")


for theme, t in THEMES.items():
    chart("loading", "Loading times, on a real PC", LOADS, 290, 22, 30, t, theme)
    chart("reading", "Reading about 1 GB of each game, 4 files at a time", [(n, "", v) for n, v in READS], 190, 14, 20, t, theme)
