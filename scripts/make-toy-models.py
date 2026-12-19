#!/usr/bin/env python3
"""Writes examples/models/toys.glb and toys.gltf: a small glTF model made for
the graphics module's tests and examples (public domain, like this script).

Two nodes: a red pyramid with no normals (lit flat) at x = -1, and a group
at x = 1 holding a textured square panel (the checker image, embedded),
turned a quarter around y. The .gltf holds the same, its buffer and image
as data: URIs.

    python3 scripts/make-toy-models.py
"""
import base64
import json
import struct
from pathlib import Path

root = Path(__file__).resolve().parent.parent
image = (root / "examples/images/checker.png").read_bytes()

# The pyramid: a square base of 1 by 1 at y = 0, its top at y = 1.
pyramid_points = [(-0.5, 0, -0.5), (0.5, 0, -0.5), (0.5, 0, 0.5), (-0.5, 0, 0.5), (0, 1, 0)]
pyramid_triangles = [0, 1, 2, 0, 2, 3, 3, 2, 4, 2, 1, 4, 1, 0, 4, 0, 3, 4]
# The panel: 1 by 1 in x and y, facing +z.
panel_points = [(-0.5, 0, 0), (0.5, 0, 0), (0.5, 1, 0), (-0.5, 1, 0)]
panel_normals = [(0, 0, 1)] * 4
panel_surface = [(0, 1), (1, 1), (1, 0), (0, 0)]
panel_triangles = [0, 1, 2, 0, 2, 3]

chunks = []
views = []


def add(data, target=None):
    while sum(len(chunk) for chunk in chunks) % 4:
        chunks.append(b"\0")
    offset = sum(len(chunk) for chunk in chunks)
    chunks.append(data)
    view = {"buffer": 0, "byteOffset": offset, "byteLength": len(data)}
    if target:
        view["target"] = target
    views.append(view)
    return len(views) - 1


def floats(items):
    return b"".join(struct.pack("<" + "f" * len(item), *item) for item in items)


def shorts(items):
    return struct.pack("<" + "H" * len(items), *items)


accessors = []


def accessor(view, kind, count, component, low=None, high=None):
    entry = {"bufferView": view, "componentType": component, "count": count, "type": kind}
    if low is not None:
        entry["min"], entry["max"] = low, high
    accessors.append(entry)
    return len(accessors) - 1


def bounds(points):
    return [min(point[axis] for point in points) for axis in range(3)], [
        max(point[axis] for point in points) for axis in range(3)
    ]


pyramid_position = accessor(
    add(floats(pyramid_points), 34962), "VEC3", len(pyramid_points), 5126, *bounds(pyramid_points)
)
pyramid_index = accessor(add(shorts(pyramid_triangles), 34963), "SCALAR", len(pyramid_triangles), 5123)
panel_position = accessor(
    add(floats(panel_points), 34962), "VEC3", len(panel_points), 5126, *bounds(panel_points)
)
panel_normal = accessor(add(floats(panel_normals), 34962), "VEC3", 4, 5126)
panel_uv = accessor(add(floats(panel_surface), 34962), "VEC2", 4, 5126)
panel_index = accessor(add(shorts(panel_triangles), 34963), "SCALAR", len(panel_triangles), 5123)
image_view = add(image)

binary = b"".join(chunks)
while len(binary) % 4:
    binary += b"\0"

document = {
    "asset": {"version": "2.0", "generator": "scripts/make-toy-models.py"},
    "scene": 0,
    "scenes": [{"nodes": [0, 1]}],
    "nodes": [
        {"name": "pyramid", "mesh": 0, "translation": [-1, 0, 0]},
        {"name": "group", "translation": [1, 0, 0], "children": [2]},
        {"name": "panel", "mesh": 1, "rotation": [0, 0.7071068, 0, 0.7071068]},
    ],
    "meshes": [
        {"primitives": [{"attributes": {"POSITION": pyramid_position}, "indices": pyramid_index, "material": 0}]},
        {
            "primitives": [
                {
                    "attributes": {"POSITION": panel_position, "NORMAL": panel_normal, "TEXCOORD_0": panel_uv},
                    "indices": panel_index,
                    "material": 1,
                }
            ]
        },
    ],
    "materials": [
        {"pbrMetallicRoughness": {"baseColorFactor": [0.85, 0.2, 0.2, 1], "metallicFactor": 0, "roughnessFactor": 0.6}},
        {
            "pbrMetallicRoughness": {"baseColorTexture": {"index": 0}, "metallicFactor": 0, "roughnessFactor": 1},
            "doubleSided": True,
        },
    ],
    "textures": [{"source": 0}],
    "images": [{"bufferView": image_view, "mimeType": "image/png"}],
    "accessors": accessors,
    "bufferViews": views,
    "buffers": [{"byteLength": len(binary)}],
}

text = json.dumps(document, separators=(",", ":")).encode()
while len(text) % 4:
    text += b" "
glb = struct.pack("<III", 0x46546C67, 2, 12 + 8 + len(text) + 8 + len(binary))
glb += struct.pack("<II", len(text), 0x4E4F534A) + text
glb += struct.pack("<II", len(binary), 0x004E4942) + binary
(root / "examples/models/toys.glb").write_bytes(glb)

# The same as .gltf: the buffer, image included, as a data: URI.
document["buffers"] = [
    {"byteLength": len(binary), "uri": "data:application/octet-stream;base64," + base64.b64encode(binary).decode()}
]
(root / "examples/models/toys.gltf").write_text(json.dumps(document, indent=1) + "\n")
