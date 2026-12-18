#!/usr/bin/env python3
"""Generate an original open-source macOS .icns icon for Genseng Browser."""

from __future__ import annotations

import math
import pathlib
import shutil
import struct
import subprocess
import tempfile
import zlib


def write_png(path: pathlib.Path, width: int, height: int, rgba: bytes) -> None:
    def chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    stride = width * 4
    rows = bytearray()
    for y in range(height):
        rows.append(0)
        start = y * stride
        rows.extend(rgba[start : start + stride])

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    png = (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(rows), 9))
        + chunk(b"IEND", b"")
    )
    path.write_bytes(png)


def clamp01(v: float) -> float:
    return 0.0 if v < 0.0 else (1.0 if v > 1.0 else v)


def smoothstep(edge0: float, edge1: float, x: float) -> float:
    t = clamp01((x - edge0) / (edge1 - edge0))
    return t * t * (3.0 - 2.0 * t)


def render_base_icon(size: int = 256) -> bytes:
    buf = bytearray(size * size * 4)
    half = size * 0.5
    pad = size * 0.095
    rx = half - pad
    radius = size * 0.185

    for py in range(size):
        fy = (py + 0.5 - half) / half
        for px in range(size):
            fx = (px + 0.5 - half) / half
            # Rounded-square SDF in pixel coordinates
            ax = abs(px + 0.5 - half) - (rx - radius)
            ay = abs(py + 0.5 - half) - (rx - radius)
            qx = max(ax, 0.0)
            qy = max(ay, 0.0)
            sd_box = math.hypot(qx, qy) + min(max(ax, ay), 0.0) - radius
            alpha = 1.0 - smoothstep(-1.2, 1.2, sd_box)

            if alpha <= 0.001:
                idx = (py * size + px) * 4
                buf[idx : idx + 4] = b"\x00\x00\x00\x00"
                continue

            # Forest-emerald to deep slate-teal vertical gradient
            grad = clamp01((py / size))
            bg_r = 16.0 * (1.0 - grad) + 12.0 * grad
            bg_g = 94.0 * (1.0 - grad) + 56.0 * grad
            bg_b = 76.0 * (1.0 - grad) + 54.0 * grad

            # Subtle inner compass ring glow
            r_norm = math.hypot(fx, fy)
            ring_sd = abs(r_norm - 0.54) - 0.075
            theta = math.atan2(fy, fx)  # -pi..pi, +x=0, +y=down
            # Open right sector from -0.45 rad to +0.18 rad for 'G' arc
            gap = (-0.55 < theta < 0.05)
            in_arc = (not gap) and (ring_sd < 0.025)
            arc_cov = 0.0 if gap else (1.0 - smoothstep(-0.02, 0.02, ring_sd))

            # Horizontal crossbar for 'G': x in [0.02, 0.58], |y| <= 0.075
            bar_sd_x = max(-fx + 0.02, fx - 0.60)
            bar_sd_y = abs(fy - 0.03) - 0.072
            bar_sd = max(bar_sd_x, bar_sd_y)
            bar_cov = 1.0 - smoothstep(-0.02, 0.02, bar_sd)

            # Vertical drop stem on right side of bar
            stem_sd = max(abs(fx - 0.53) - 0.072, max(0.03 - fy, fy - 0.34))
            stem_cov = 1.0 - smoothstep(-0.02, 0.02, stem_sd)

            glyph = max(arc_cov, max(bar_cov, stem_cov)) if (in_arc or bar_cov > 0.0 or stem_cov > 0.0) else 0.0

            # Warm ivory glyph over deep emerald background
            r = bg_r * (1.0 - glyph) + 245.0 * glyph
            g = bg_g * (1.0 - glyph) + 247.0 * glyph
            b = bg_b * (1.0 - glyph) + 239.0 * glyph

            idx = (py * size + px) * 4
            buf[idx] = int(clamp01(r / 255.0) * 255)
            buf[idx + 1] = int(clamp01(g / 255.0) * 255)
            buf[idx + 2] = int(clamp01(b / 255.0) * 255)
            buf[idx + 3] = int(alpha * 255)
    return bytes(buf)


def build_icns(output: pathlib.Path) -> None:
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        tmp_dir = pathlib.Path(tmp)
        base_png = tmp_dir / "base256.png"
        write_png(base_png, 256, 256, render_base_icon(256))

        iconset = tmp_dir / "Genseng.iconset"
        iconset.mkdir()

        specs = [
            ("icon_16x16.png", 16),
            ("icon_16x16@2x.png", 32),
            ("icon_32x32.png", 32),
            ("icon_32x32@2x.png", 64),
            ("icon_128x128.png", 128),
            ("icon_128x128@2x.png", 256),
            ("icon_256x256.png", 256),
            ("icon_256x256@2x.png", 512),
            ("icon_512x512.png", 512),
            ("icon_512x512@2x.png", 1024),
        ]
        for name, px in specs:
            dst = iconset / name
            if px == 256:
                shutil.copyfile(base_png, dst)
            else:
                subprocess.run(
                    ["sips", "-z", str(px), str(px), str(base_png), "--out", str(dst)],
                    check=True,
                    stdout=subprocess.DEVNULL,
                )

        subprocess.run(
            ["iconutil", "-c", "icns", str(iconset), "-o", str(output)],
            check=True,
        )


if __name__ == "__main__":
    root = pathlib.Path(__file__).resolve().parent.parent
    build_icns(root / "packaging" / "icon.icns")
