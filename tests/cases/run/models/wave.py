# Makes wave.glb (animated, skinned, with a shape to grow into) and bumps.png
# (a normal map): python3 wave.py wave.glb bumps.png
import json, math, struct, sys, zlib

out = sys.argv[1]
blob = b""
views = []
accs = []


def add(fmt, ctype, typ, rows, minmax=False):
    global blob
    while len(blob) % 4:
        blob += b"\0"
    data = b"".join(struct.pack("<" + fmt, *r) for r in rows)
    views.append(dict(buffer=0, byteOffset=len(blob), byteLength=len(data)))
    blob += data
    a = dict(bufferView=len(views) - 1, componentType=ctype, count=len(rows), type=typ)
    if minmax:
        a["min"] = [min(r[i] for r in rows) for i in range(len(rows[0]))]
        a["max"] = [max(r[i] for r in rows) for i in range(len(rows[0]))]
    accs.append(a)
    return len(accs) - 1


def png(w, h, f):
    raw = b"".join(b"\0" + b"".join(bytes(f(x, y)) for x in range(w)) for y in range(h))

    def c(t, d):
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d))

    return (
        b"\x89PNG\r\n\x1a\n"
        + c(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
        + c(b"IDAT", zlib.compress(raw))
        + c(b"IEND", b"")
    )


def quad(x0, x1, y0, y1, rows=1):
    p = []
    n = []
    uv = []
    ix = []
    for r in range(rows + 1):
        y = y0 + (y1 - y0) * r / rows
        p += [(x0, y, 0), (x1, y, 0)]
        n += [(0, 0, 1)] * 2
        uv += [(0, 1 - r / rows), (1, 1 - r / rows)]
    for r in range(rows):
        a = 2 * r
        ix += [(a,), (a + 1,), (a + 3,), (a,), (a + 3,), (a + 2,)]
    return p, n, uv, ix


def prim(q, mat, **more):
    p, n, uv, ix = q
    at = dict(
        POSITION=add("3f", 5126, "VEC3", p, True),
        NORMAL=add("3f", 5126, "VEC3", n),
        TEXCOORD_0=add("2f", 5126, "VEC2", uv),
    )
    at.update(more.pop("attributes", {}))
    return dict(
        attributes=at, indices=add("H", 5123, "SCALAR", ix), material=mat, **more
    )


# 0: a square whose node slides; 1: a tall strip bent by a skin; 2: a square that grows by a shape.
square = quad(-0.4, 0.4, -0.4, 0.4)
strip = quad(-0.2, 0.2, 0, 2, 4)
j = []
w = []
for r in range(5):
    t = max(0, min(1, (r - 1) / 2))
    j += [(0, 1, 0, 0)] * 2
    w += [(1 - t, t, 0, 0)] * 2
pj = add("4B", 5121, "VEC4", j)
pw = add("4f", 5126, "VEC4", w)
grow = add("3f", 5126, "VEC3", [(x, y, 0) for x, y, _ in square[0]], True)
meshes = [
    dict(primitives=[prim(square, 0)]),
    dict(primitives=[prim(strip, 1, attributes=dict(JOINTS_0=pj, WEIGHTS_0=pw))]),
    dict(primitives=[prim(square, 2, targets=[dict(POSITION=grow)])], weights=[0]),
]
I = lambda y: (1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, -y, 0, 1)
inv = add("16f", 5126, "MAT4", [I(0), I(1)])
t = add("f", 5126, "SCALAR", [(0,), (1,), (2,)], True)
slide = add("3f", 5126, "VEC3", [(-2, 0, 0), (-2, 1, 0), (-2, 0, 0)])
s = math.sin(math.pi / 4)
turn = add("4f", 5126, "VEC4", [(0, 0, 0, 1), (0, 0, s, s), (0, 0, 0, 1)])
wt = add("f", 5126, "SCALAR", [(0,), (1,), (0,)])
t2 = add("f", 5126, "SCALAR", [(0,), (0.5,)], True)
jump = add("3f", 5126, "VEC3", [(-2, 0, 0), (-2, -1, 0)])


def ch(i, node, path):
    return dict(sampler=i, target=dict(node=node, path=path))


nodes = [
    dict(mesh=0, translation=[-2, 0, 0]),
    dict(mesh=1, skin=0),
    dict(children=[3]),
    dict(translation=[0, 1, 0]),
    dict(mesh=2, translation=[2, 0, 0]),
]


def col(r, g, b):
    return dict(
        pbrMetallicRoughness=dict(
            baseColorFactor=[r, g, b, 1], metallicFactor=0, roughnessFactor=1
        )
    )


g = dict(
    asset=dict(version="2.0"),
    scene=0,
    scenes=[dict(nodes=[0, 1, 2, 4])],
    nodes=nodes,
    meshes=meshes,
    materials=[col(1, 0.2, 0.2), col(0.2, 0.9, 0.3), col(0.3, 0.4, 1)],
    skins=[dict(joints=[2, 3], inverseBindMatrices=inv)],
    animations=[
        dict(
            name="wave",
            samplers=[
                dict(input=t, output=slide),
                dict(input=t, output=turn),
                dict(input=t, output=wt),
            ],
            channels=[
                ch(0, 0, "translation"),
                ch(1, 3, "rotation"),
                ch(2, 4, "weights"),
            ],
        ),
        dict(
            name="jump",
            samplers=[dict(input=t2, output=jump, interpolation="STEP")],
            channels=[ch(0, 0, "translation")],
        ),
    ],
    accessors=accs,
    bufferViews=views,
)
while len(blob) % 4:
    blob += b"\0"
g["buffers"] = [dict(byteLength=len(blob))]
js = json.dumps(g, separators=(",", ":")).encode()
js += b" " * (-len(js) % 4)
open(out, "wb").write(
    struct.pack("<4sII", b"glTF", 2, 12 + 8 + len(js) + 8 + len(blob))
    + struct.pack("<I4s", len(js), b"JSON")
    + js
    + struct.pack("<I4s", len(blob), b"BIN\0")
    + blob
)


# A normal map of round bumps (4 by 4), green up.
def bump(x, y):
    u = (x % 16 - 7.5) / 7
    v = (y % 16 - 7.5) / 7
    d = u * u + v * v
    if d >= 1:
        return (128, 128, 255)
    return (
        int(127.5 + 127.5 * u * 0.9),
        int(127.5 - 127.5 * v * 0.9),
        int(127.5 + 127.5 * math.sqrt(max(0, 1 - 0.81 * d))),
    )


if len(sys.argv) > 2:
    open(sys.argv[2], "wb").write(png(64, 64, bump))
