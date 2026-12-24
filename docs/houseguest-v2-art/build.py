#!/usr/bin/env python3
"""Build all Houseguest v2 ('Isako's Workshop') easel sprites and contact sheet."""
import concurrent.futures
import math
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

EASEL = "/etc/profiles/per-user/svein/bin/easel"
ART_DIR = Path(__file__).resolve().parent
REPO_ROOT = ART_DIR.parent.parent
OUT_DIR = REPO_ROOT / "dessplay" / "src" / "ui" / "factory_view" / "sprites"
SPRITES_SRC = ART_DIR / "sprites"
PARTS_DIR = ART_DIR / "parts"
PALETTE_PATH = ART_DIR / "palette.easel"
SHEET_OUT = Path("/tmp/isako-sheet.png")

# Exact manifest: (name, width, height, group)
MANIFEST = [
    # Isako (6 poses, STRICTLY IDENTICAL 64x80 canvas & head scale)
    ("isako_stand", 64, 80, "isako"),
    ("isako_walk1", 64, 80, "isako"),
    ("isako_walk2", 64, 80, "isako"),
    ("isako_desk", 64, 80, "isako"),
    ("isako_sofa", 64, 80, "isako"),
    ("isako_visor", 64, 80, "isako"),
    # Mojo (3 poses, IDENTICAL 32x32 canvas)
    ("mojo_bounce", 32, 32, "mojo"),
    ("mojo_treat", 32, 32, "mojo"),
    ("mojo_sleep", 32, 32, "mojo"),
    # Workbench
    ("alcove_workbench", 64, 48, "props1"),
    # Desk ladder
    ("crate_planning_table", 64, 48, "props1"),
    ("iron_drafting_desk", 64, 48, "props1"),
    ("triple_crt_rack", 80, 48, "props1"),
    # Bed ladder
    ("bedroll_pallet", 80, 48, "props2"),
    ("camp_cot", 80, 48, "props2"),
    ("sage_sofa_futon", 80, 48, "props2"),
    # Light ladder
    ("coal_oil_lamp", 48, 48, "props3"),
    ("amber_work_lamp", 48, 48, "props3"),
    ("electric_strip_light", 64, 32, "props3"),
    # Pantry ladder
    ("corner_provision_stack", 48, 48, "props3"),
    ("brass_kettle_bar", 64, 48, "props3"),
    ("mini_fridge", 48, 56, "props3"),
    # Wall/Vanity ladder
    ("chalk_wallboard", 64, 48, "props4"),
    ("pointless_bookshelf", 64, 56, "props4"),
    ("relay_globe", 48, 56, "props4"),
    # Media ladder
    ("handheld_monitor", 48, 48, "props4"),
    ("retro_crt_tv_a", 64, 56, "props4"),
    ("retro_crt_tv_b", 64, 56, "props4"),
    # Pet ladder
    ("folded_rag", 48, 32, "props5"),
    ("mojo_basket", 48, 36, "props5"),
    ("mojo_cushion", 48, 36, "props5"),
]


def shift_coords_in_line(line: str, dx: float, dy: float) -> str:
    """Shift geometric coordinates in an easel script line by (dx, dy)."""
    if dx == 0.0 and dy == 0.0:
        return line
    stripped = line.lstrip()
    if not stripped or stripped.startswith("#"):
        return line

    def fmt(v: float) -> str:
        return f"{v:.2f}".rstrip("0").rstrip(".") or "0"

    def shift_fn(m: re.Match) -> str:
        fn = m.group(1)
        args = [a.strip() for a in m.group(2).split(",")]
        if fn in ("rect", "rrect", "ellipse", "circle", "arc"):
            x = float(args[0]) + dx
            y = float(args[1]) + dy
            args[0] = fmt(x)
            args[1] = fmt(y)
            return f"{fn}({','.join(args)})"
        elif fn in ("poly", "blob"):
            parts = []
            for pt in m.group(2).split(";"):
                pt = pt.strip()
                if pt.startswith("$"):
                    parts.append(pt)
                else:
                    xs, ys = pt.split(",")
                    parts.append(f"{fmt(float(xs)+dx)},{fmt(float(ys)+dy)}")
            return f"{fn}({';'.join(parts)})"
        return m.group(0)

    # First shift function calls: rect(...), rrect(...), ellipse(...), circle(...), arc(...), poly(...), blob(...)
    out = re.sub(
        r"\b(rect|rrect|ellipse|circle|arc|poly|blob)\(([^)]*)\)",
        shift_fn,
        line,
    )

    # Next shift bare point lists in path=... or set var=x,y;x,y;...
    def shift_ptlist(m: re.Match) -> str:
        prefix = m.group(1)
        body = m.group(2)
        pts = []
        for pt in body.split(";"):
            xs, ys = pt.split(",")
            pts.append(f"{fmt(float(xs)+dx)},{fmt(float(ys)+dy)}")
        return prefix + ";".join(pts)

    out = re.sub(
        r"(\b(?:path=|[a-zA-Z_]\w*=))(-?\d+(?:\.\d+)?,-?\d+(?:\.\d+)?(?:;-?\d+(?:\.\d+)?,-?\d+(?:\.\d+)?)+)",
        shift_ptlist,
        out,
    )
    return out


def expand_rrect(text: str) -> str:
    def rr(m: re.Match) -> str:
        x, y, w, h, r = [float(v) for v in m.group(1).split(",")]
        r = min(r, w / 2.0, h / 2.0)
        pts = []
        for cx, cy, a0 in (
            (x + w - r, y + r, -90),
            (x + w - r, y + h - r, 0),
            (x + r, y + h - r, 90),
            (x + r, y + r, 180),
        ):
            for i in range(7):
                a = math.radians(a0 + i * 15)
                pts.append(f"{cx + r * math.cos(a):.2f},{cy + r * math.sin(a):.2f}")
        return "poly(" + ";".join(pts) + ")"

    return re.sub(r"rrect\(([^)]*)\)", rr, text)


def preprocess(src_path: Path) -> str:
    raw = src_path.read_text(encoding="utf-8")
    out_lines = []
    for line in raw.splitlines():
        m = re.match(
            r"^\s*@include\s+([a-zA-Z0-9_./-]+)(?:\s+dx=([-0-9.]+))?(?:\s+dy=([-0-9.]+))?\s*$",
            line,
        )
        if m:
            inc_name = m.group(1)
            dx = float(m.group(2) or 0.0)
            dy = float(m.group(3) or 0.0)
            inc_path = PARTS_DIR / inc_name
            for inc_line in inc_path.read_text(encoding="utf-8").splitlines():
                out_lines.append(shift_coords_in_line(inc_line, dx, dy))
        else:
            out_lines.append(line)
    return expand_rrect("\n".join(out_lines) + "\n")


def build_one(entry):
    name, w, h, _group = entry
    src = SPRITES_SRC / f"{name}.easel"
    if not src.exists():
        raise FileNotFoundError(f"Missing source script: {src}")
    palette_text = expand_rrect(PALETTE_PATH.read_text(encoding="utf-8"))
    body_text = preprocess(src)
    out_png = OUT_DIR / f"{name}.png"

    with tempfile.TemporaryDirectory(prefix=f"easel_{name}_") as tmp:
        doc = Path(tmp) / f"{name}.easel"
        subprocess.run(
            [EASEL, "new", str(doc), "--size", f"{w}x{h}", "--bg", "transparent"],
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        p1 = subprocess.run(
            [EASEL, "apply", str(doc), "-m", "palette"],
            input=palette_text,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        if p1.returncode != 0:
            raise RuntimeError(f"{name} palette failed:\n{p1.stderr}\n{p1.stdout}")
        p2 = subprocess.run(
            [EASEL, "apply", str(doc), "-m", name],
            input=body_text,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        if p2.returncode != 0:
            raise RuntimeError(f"{name} body failed:\n{p2.stderr}\n{p2.stdout}")
        subprocess.run(
            [EASEL, "export", str(doc), "-o", str(out_png), "--scale", "1"],
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
    return name, out_png


def png_dims(path: Path):
    data = path.read_bytes()
    assert data[:8] == b"\x89PNG\r\n\x1a\n", f"Not PNG: {path}"
    w, h = struct.unpack(">II", data[16:24])
    return w, h, len(data)


def build_contact_sheet():
    """Compose all 31 sprites onto /tmp/isako-sheet.png over #1e2127 using easel."""
    # Layout rows neatly at 2x scale for crystal-clear inspection!
    rows = [
        [e for e in MANIFEST if e[3] == "isako"],
        [e for e in MANIFEST if e[3] == "mojo"] + [e for e in MANIFEST if e[3] == "props5"],
        [e for e in MANIFEST if e[3] == "props1"],
        [e for e in MANIFEST if e[3] == "props2"],
        [e for e in MANIFEST if e[3] == "props3"],
        [e for e in MANIFEST if e[3] == "props4"],
    ]
    pad = 12
    row_gap = 16
    placements = []
    y = pad
    max_w = 0
    row_guides = []
    for row in rows:
        x = pad
        row_h = max(e[2] for e in row)
        row_guides.append((y, row_h))
        for name, w, h, _ in row:
            # Align bottom of sprites within each row to check floor & head scale!
            dy = row_h - h
            placements.append((name, x, y + dy, w, h))
            x += w + pad
        max_w = max(max_w, x)
        y += row_h + row_gap

    sheet_w = max_w
    sheet_h = y

    with tempfile.TemporaryDirectory(prefix="easel_sheet_") as tmp:
        doc = Path(tmp) / "sheet.easel"
        subprocess.run(
            [EASEL, "new", str(doc), "--size", f"{sheet_w}x{sheet_h}", "--bg", "#1e2127"],
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        for name, _, _, _, _ in placements:
            subprocess.run(
                [EASEL, "import", str(doc), str(OUT_DIR / f"{name}.png"), "--name", name],
                check=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
        lines = []
        # Subtle alignment guides on row 0 (Isako row) for crown/chin/floor verification
        y0, rh0 = row_guides[0]
        lines.append(f"stroke path=0,{y0+6};{sheet_w},{y0+6} width=0.5 color=#404654 alpha=0.5 smooth=false")
        lines.append(f"stroke path=0,{y0+36};{sheet_w},{y0+36} width=0.5 color=#404654 alpha=0.5 smooth=false")
        lines.append(f"stroke path=0,{y0+76};{sheet_w},{y0+76} width=0.5 color=#404654 alpha=0.5 smooth=false")
        # Subtle cell boxes behind every sprite so transparent bounds are easy to judge
        for name, x, yy, w, h in placements:
            lines.append(f"stroke path=rect({x},{yy},{w},{h}) width=0.6 color=#2c313c")
            lines.append(f"image src={name} at={x},{yy}")
        p = subprocess.run(
            [EASEL, "apply", str(doc), "-m", "sheet"],
            input="\n".join(lines) + "\n",
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        if p.returncode != 0:
            raise RuntimeError(f"sheet apply failed:\n{p.stderr}\n{p.stdout}")
        subprocess.run(
            [EASEL, "export", str(doc), "-o", str(SHEET_OUT), "--scale", "2"],
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
    print(f"Contact sheet exported: {SHEET_OUT} ({sheet_w*2}x{sheet_h*2} px @2x)")


def main():
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    only = set(sys.argv[1:])
    targets = [e for e in MANIFEST if not only or e[0] in only]
    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as ex:
        futs = [ex.submit(build_one, e) for e in targets]
        for fut in concurrent.futures.as_completed(futs):
            name, path = fut.result()
    total = 0
    for name, ew, eh, _ in MANIFEST:
        p = OUT_DIR / f"{name}.png"
        if p.exists():
            w, h, sz = png_dims(p)
            assert (w, h) == (ew, eh), f"{name}: expected {ew}x{eh}, got {w}x{h}"
            total += sz
            print(f"  {name:26s} {w:2d}x{h:2d}  {sz:6d} B")
    print(f"TOTAL: {len(MANIFEST)} sprites, {total} bytes ({total/1024:.1f} KiB)")
    if not only:
        build_contact_sheet()


if __name__ == "__main__":
    main()
