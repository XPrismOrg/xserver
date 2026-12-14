#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Build the 3D XPrism mark from the facets of doc/logo/icon.svg.

The mark is extruded: the thick stroke, cut into facets in the colours of
the spectrum, is deeper than the thin stroke, whose two pieces stop short
of it by the same gap as in the SVG's mask. Writes

  xprism-mark.obj, xprism-mark.mtl   the model, for any 3D program
  mark-geometry.h                    the same triangles for spin.c

Run it again after changing the mark: python3 make-model.py
"""

import math
import os

HERE = os.path.dirname(os.path.abspath(__file__))

# SVG coordinates (icon.svg); y grows downwards
CENTER = (128.0, 128.0)
SCALE = 1.0 / 94.0              # model units: the mark is about 2 wide
THICK_DEPTH = 40.0              # in SVG units
THIN_DEPTH = 24.0
GAP = 8.0                       # the mask's stroke-width / 2

# the thick stroke's facets, top to bottom, as in icon.svg
THICK_FACETS = [
    ((44.0, 34.0), (104.0, 34.0), (62.0, 65.3), "ff8585"),
    ((104.0, 34.0), (122.0, 65.3), (62.0, 65.3), "ff3b3b"),
    ((62.0, 65.3), (122.0, 65.3), (140.0, 96.7), "ff8a00"),
    ((62.0, 65.3), (140.0, 96.7), (80.0, 96.7), "c76c00"),
    ((80.0, 96.7), (140.0, 96.7), (98.0, 128.0), "ffe461"),
    ((140.0, 96.7), (158.0, 128.0), (98.0, 128.0), "ffd400"),
    ((98.0, 128.0), (158.0, 128.0), (176.0, 159.3), "21d07a"),
    ((98.0, 128.0), (176.0, 159.3), (116.0, 159.3), "1aa25f"),
    ((116.0, 159.3), (176.0, 159.3), (134.0, 190.7), "74baff"),
    ((176.0, 159.3), (194.0, 190.7), (134.0, 190.7), "1e90ff"),
    ((134.0, 190.7), (194.0, 190.7), (212.0, 222.0), "8a3ffc"),
    ((134.0, 190.7), (212.0, 222.0), (152.0, 222.0), "6c31c5"),
]
# the base colour of each band, for the thick stroke's sides
BANDS = ["ff3b3b", "ff8a00", "ffd400", "21d07a", "1e90ff", "8a3ffc"]
LEFT_EDGE = [(44.0, 34.0), (62.0, 65.3), (80.0, 96.7), (98.0, 128.0),
             (116.0, 159.3), (134.0, 190.7), (152.0, 222.0)]
RIGHT_EDGE = [(104.0, 34.0), (122.0, 65.3), (140.0, 96.7), (158.0, 128.0),
              (176.0, 159.3), (194.0, 190.7), (212.0, 222.0)]

# the thin stroke's facets; the mask cuts the thick stroke out of them
THIN_FACETS = [
    ((190.0, 34.0), (212.0, 34.0), (117.0, 128.0), "ffffff"),
    ((212.0, 34.0), (139.0, 128.0), (117.0, 128.0), "e2e8f0"),
    ((117.0, 128.0), (139.0, 128.0), (44.0, 222.0), "e2e8f0"),
    ((139.0, 128.0), (66.0, 222.0), (44.0, 222.0), "cbd5e1"),
]
THIN_SIDE = "94a3b8"


def side(a, b, p):
    """> 0 when p is left of the line a->b, in SVG coordinates."""
    return (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])


def cut_beyond(a, b, dist, centre):
    """The line a->b moved dist units away from centre, and a test for the
    points beyond it (on the side away from centre)."""
    dx, dy = b[0] - a[0], b[1] - a[1]
    n = math.hypot(dx, dy)
    ox, oy = dy / n * dist, -dx / n * dist
    if side(a, b, centre) * side(a, b, (a[0] + ox, a[1] + oy)) > 0:
        ox, oy = -ox, -oy           # that way was towards the centre
    la, lb = (a[0] + ox, a[1] + oy), (b[0] + ox, b[1] + oy)
    centre_side = side(la, lb, centre)
    return la, lb, (lambda p: side(la, lb, p) * centre_side <= 0)


def clip(poly, la, lb, inside):
    """Sutherland-Hodgman: the part of a convex polygon where inside(p)."""
    a, b = la, lb
    out = []
    for i, cur in enumerate(poly):
        prev = poly[i - 1]
        if inside(cur):
            if not inside(prev):
                out.append(intersect(prev, cur, a, b))
            out.append(cur)
        elif inside(prev):
            out.append(intersect(prev, cur, a, b))
    return out


def intersect(p, q, a, b):
    sp, sq = side(a, b, p), side(a, b, q)
    t = sp / (sp - sq)
    return (p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t)


def rgb(hexstr):
    return tuple(int(hexstr[i:i + 2], 16) / 255.0 for i in (0, 2, 4))


def shade(hexstr, f):
    return "%02x%02x%02x" % tuple(min(255, int(c * 255 * f + 0.5)) for c in rgb(hexstr))


class Mesh:
    def __init__(self):
        self.tris = []          # ((p0, p1, p2), normal, colour)

    def add(self, pts, colour):
        """A triangle or a quad; quads are split."""
        a, b, c = pts[0], pts[1], pts[2]
        u = [b[i] - a[i] for i in range(3)]
        v = [c[i] - a[i] for i in range(3)]
        n = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]]
        ln = math.sqrt(sum(x * x for x in n)) or 1.0
        n = tuple(x / ln for x in n)
        self.tris.append(((a, b, c), n, colour))
        if len(pts) == 4:
            self.tris.append(((a, c, pts[3]), n, colour))


def to3d(p, z):
    """SVG point to model space: centred, y up."""
    return ((p[0] - CENTER[0]) * SCALE, (CENTER[1] - p[1]) * SCALE, z * SCALE)


def ccw(tri):
    """Counter-clockwise as seen from +z (SVG's y is flipped)."""
    a, b, c = tri
    return tri if side(a, b, c) < 0 else (a, c, b)


def extrude_face(mesh, tri, depth, colour, back_colour):
    a, b, c = ccw(tri)
    h = depth / 2
    mesh.add([to3d(a, h), to3d(b, h), to3d(c, h)], colour)
    mesh.add([to3d(a, -h), to3d(c, -h), to3d(b, -h)], back_colour)


def extrude_side(mesh, p, q, depth, colour, outward_ref):
    """A side wall along p->q, facing away from outward_ref."""
    h = depth / 2
    quad = [to3d(p, h), to3d(p, -h), to3d(q, -h), to3d(q, h)]
    # make the wall face away from the inside point
    if side(p, q, outward_ref) < 0:
        quad = [quad[0], quad[3], quad[2], quad[1]]
    mesh.add(quad, colour)


def build():
    mesh = Mesh()

    # thick stroke: faceted front, darker back, a band of colour per side
    for a, b, c, col in THICK_FACETS:
        extrude_face(mesh, (a, b, c), THICK_DEPTH, col, shade(col, 0.55))
    inside = (128.0, 128.0)
    for i in range(6):
        extrude_side(mesh, LEFT_EDGE[i], LEFT_EDGE[i + 1], THICK_DEPTH,
                     shade(BANDS[i], 0.78), inside)
        extrude_side(mesh, RIGHT_EDGE[i], RIGHT_EDGE[i + 1], THICK_DEPTH,
                     shade(BANDS[i], 0.78), inside)
    extrude_side(mesh, LEFT_EDGE[0], RIGHT_EDGE[0], THICK_DEPTH,
                 shade(BANDS[0], 0.9), inside)
    extrude_side(mesh, LEFT_EDGE[-1], RIGHT_EDGE[-1], THICK_DEPTH,
                 shade(BANDS[-1], 0.9), inside)

    # thin stroke: the parts beyond the thick stroke's edges, moved out by GAP
    cuts = [cut_beyond(RIGHT_EDGE[0], RIGHT_EDGE[-1], GAP, inside),
            cut_beyond(LEFT_EDGE[0], LEFT_EDGE[-1], GAP, inside)]
    for a, b, c, col in THIN_FACETS:
        for cut in cuts:
            part = clip([a, b, c], *cut)
            if len(part) < 3:
                continue
            for j in range(1, len(part) - 1):
                extrude_face(mesh, (part[0], part[j], part[j + 1]), THIN_DEPTH,
                             col, shade(col, 0.6))
    # side walls: the outline of each piece (the union of its clipped facets)
    for cut in cuts:
        outline = clip([(190.0, 34.0), (212.0, 34.0), (66.0, 222.0), (44.0, 222.0)], *cut)
        assert len(outline) >= 3, "a thin piece vanished"
        cx = sum(p[0] for p in outline) / len(outline)
        cy = sum(p[1] for p in outline) / len(outline)
        for i in range(len(outline)):
            extrude_side(mesh, outline[i], outline[(i + 1) % len(outline)], THIN_DEPTH,
                         THIN_SIDE, (cx, cy))
    return mesh


def write_obj(mesh):
    colours = sorted({c for _, _, c in mesh.tris})
    with open(os.path.join(HERE, "xprism-mark.mtl"), "w") as f:
        f.write("# XPrism mark, generated by make-model.py\n")
        for c in colours:
            r, g, b = rgb(c)
            f.write(f"newmtl c{c}\nKd {r:.4f} {g:.4f} {b:.4f}\nKa 0 0 0\nKs 0.25 0.25 0.25\nNs 40\n\n")
    with open(os.path.join(HERE, "xprism-mark.obj"), "w") as f:
        f.write("# XPrism mark, generated by make-model.py from doc/logo/icon.svg\n")
        f.write("mtllib xprism-mark.mtl\no xprism-mark\n")
        vi = 1
        for i, (pts, n, _) in enumerate(mesh.tris):
            for p in pts:
                f.write("v %.5f %.5f %.5f\n" % p)
            f.write("vn %.5f %.5f %.5f\n" % n)
        cur = None
        for i, (pts, n, c) in enumerate(mesh.tris):
            if c != cur:
                f.write(f"usemtl c{c}\n")
                cur = c
            f.write(f"f {vi}//{i + 1} {vi + 1}//{i + 1} {vi + 2}//{i + 1}\n")
            vi += 3


def write_header(mesh):
    with open(os.path.join(HERE, "mark-geometry.h"), "w") as f:
        f.write("/* SPDX-License-Identifier: MIT */\n")
        f.write("/* Generated by make-model.py from doc/logo/icon.svg: do not edit. */\n")
        f.write("/* x y z, nx ny nz, r g b for each vertex of each triangle */\n")
        f.write(f"#define MARK_TRIANGLES {len(mesh.tris)}\n")
        f.write("static const float mark_vertices[MARK_TRIANGLES * 3][9] = {\n")
        for pts, n, c in mesh.tris:
            r, g, b = rgb(c)
            for p in pts:
                f.write("    { %.5ff, %.5ff, %.5ff, %.4ff, %.4ff, %.4ff, %.4ff, %.4ff, %.4ff },\n"
                        % (p + n + (r, g, b)))
        f.write("};\n")


if __name__ == "__main__":
    m = build()
    write_obj(m)
    write_header(m)
    print(f"{len(m.tris)} triangles")
