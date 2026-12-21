"""Creator operations shared by the command line and the local MCP server."""

import json
import math
from pathlib import Path
import re
import time
from uuid import UUID


class SessionError(Exception):
    def __init__(self, message, **details):
        super().__init__(message)
        self.details = details

    def result(self):
        return {**self.details, "ok": False, "error": str(self)}


LIMIT = 2_147_483_647
MONEY = {"type": "integer", "minimum": 0, "maximum": LIMIT}
ID = {"type": "string", "format": "uuid"}
FILE = {"type": "string", "minLength": 1}
XYZ = {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3}
ROT = dict(XYZ, minItems=4, maxItems=4)
PATHS = ("path", "medium", "low", "lowest", "physics")
ASSET = {
    "kind": {"enum": ["texture", "material", "mesh"]}, "name": FILE,
    **dict.fromkeys(PATHS, FILE), "material_index": MONEY,
    "scale": {"type": "number", "minimum": 0.01}, "textures": {"type": "boolean"},
}
FACE = {"kind": {"enum": ["texture", "material"]}, "face": dict(MONEY, maximum=255), "item": ID}
POSE = {"position": XYZ, "rotation": ROT, "scale": XYZ}


def schema(properties, *required):
    return {"type": "object", "properties": properties, "required": list(required), "additionalProperties": False}


SCHEMAS = {
    "upload": schema(dict(ASSET, max_cost=MONEY), "kind", "path"),
    "inspect": schema({"object": ID}, "object"),
    "rez": schema({"item": ID, "position": XYZ}, "item", "position"),
    "apply": schema(dict(FACE, object=ID), "object", "item", "kind", "face"),
    "transform": schema(dict(POSE, object=ID), "object"),
    "link": schema({"objects": {"type": "array", "items": ID, "minItems": 2, "uniqueItems": True}}, "objects"),
}
DESCRIPTIONS = {
    "upload": "Estimate an asset under --assets. Supplying max_cost authorizes payment up to that many L$. Returns inventory item IDs.",
    "inspect": "Read an owned object's transform, face count, root and loaded linkset members by UUID.",
    "rez": "Rez one copyable object inventory item at a region XYZ target. Returns the observed root UUID.",
    "apply": "Set a zero-based prim face using a texture or material inventory item UUID.",
    "transform": "Set region position, XYZW quaternion or prim size in metres. Moving a root moves the linkset.",
    "link": "Link distinct owned root UUIDs. The first is the new root.",
}
TOOLS = [{"name": "aurora_" + key, "description": DESCRIPTIONS[key], "inputSchema": value}
         for key, value in SCHEMAS.items()]


def add_commands(parser, sub):
    parser.add_argument("--assets", type=Path, help="Directory for relative import files and their dependencies")
    up = sub.add_parser("upload", help="Estimate an upload, or pay with --max-cost")
    up.add_argument("kind", choices=ASSET["kind"]["enum"])
    up.add_argument("path")
    up.add_argument("--name")
    for slot in PATHS[1:]:
        up.add_argument("--" + slot)
    up.add_argument("--scale", type=float)
    up.add_argument("--textures", action="store_true", default=None, help="Include mesh textures")
    up.add_argument("--material-index", type=int)
    up.add_argument("--max-cost", type=int)
    sub.add_parser("inspect").add_argument("object")
    rez = sub.add_parser("rez")
    rez.add_argument("item")
    rez.add_argument("--position", type=float, nargs=3, required=True)
    apply = sub.add_parser("apply")
    apply.add_argument("kind", choices=FACE["kind"]["enum"])
    apply.add_argument("object")
    apply.add_argument("face", type=int)
    apply.add_argument("item")
    move = sub.add_parser("transform")
    move.add_argument("object")
    for key, spec in POSE.items():
        move.add_argument("--" + key, type=float, nargs=spec["minItems"])
    sub.add_parser("link").add_argument("objects", nargs="+")
    deploy = sub.add_parser("deploy", help="Quote a build manifest, or execute with --max-cost")
    deploy.add_argument("manifest", type=Path)
    deploy.add_argument("--max-cost", type=int)
    deploy.add_argument("--output", type=Path, help="Capture the completed build using the manifest camera")


def configure(args, parser):
    op = args.operation
    cap = getattr(args, "max_cost", None)
    if op != "mcp":
        args.allow_edits = op in ("rez", "transform", "link", "apply") or cap is not None
        args.budget = cap or 0
    if not 0 <= args.budget <= LIMIT or args.budget and not args.allow_edits:
        parser.error("A budget requires edit access and must be a non-negative 32-bit integer")
    if op in ("upload", "deploy") and args.assets is None:
        args.assets = args.manifest.resolve().parent if op == "deploy" else Path.cwd()
    if args.assets is not None:
        if not args.assets.is_dir():
            parser.error("--assets must be a directory")
        args.assets = args.assets.resolve()
    if op == "deploy" and args.output and cap is None:
        parser.error("A quote does not produce a screenshot")


def parameters(args):
    return {k: getattr(args, k) for k in SCHEMAS[args.operation]["properties"] if getattr(args, k) is not None}


def check(value, spec, key):
    if "enum" in spec:
        valid = value in spec["enum"]
    elif spec["type"] == "object":
        valid = (isinstance(value, dict) and value.keys() <= spec["properties"].keys()
                 and value.keys() >= set(spec["required"]))
        if valid:
            for name, item in value.items():
                check(item, spec["properties"][name], f"{key}.{name}")
    elif spec["type"] == "array":
        valid = isinstance(value, list) and spec["minItems"] <= len(value) <= spec.get("maxItems", LIMIT)
        if valid:
            for item in value:
                check(item, spec["items"], key)
            if spec.get("uniqueItems"):
                valid = len(set(value)) == len(value)
    elif spec["type"] == "integer":
        valid = type(value) is int and spec["minimum"] <= value <= spec["maximum"]
    elif spec["type"] == "number":
        valid = type(value) in (int, float) and spec.get("minimum", -65536) <= value <= 65536
    elif spec["type"] == "boolean":
        valid = type(value) is bool
    else:
        valid = isinstance(value, str) and bool(value.strip()) and "\0" not in value
        if valid and spec.get("format") == "uuid":
            try:
                uid = UUID(value)
                valid = bool(uid.int) and str(uid) == value.lower()
            except ValueError:
                valid = False
    if not valid:
        raise SessionError(f"Invalid {key}")


def prepare(args, op, params):
    check(params, SCHEMAS[op], op)
    p = params.copy()
    if op == "upload":
        if args.assets is None:
            raise SessionError("Start with --assets to allow file imports")
        if p["kind"] != "mesh" and p.keys() & {"medium", "low", "lowest", "physics", "scale", "textures"}:
            raise SessionError("Mesh options require a mesh")
        if p["kind"] != "material" and "material_index" in p:
            raise SessionError("material_index requires a material")
        for slot in p.keys() & set(PATHS):
            file = Path(p[slot])
            if file.anchor or ".." in file.parts:
                raise SessionError("Import paths must be relative to --assets")
            try:
                source = (args.assets / file).resolve(strict=True)
                if not source.is_relative_to(args.assets) or not source.is_file():
                    raise SessionError("Import file outside --assets")
            except (OSError, RuntimeError) as exc:
                raise SessionError(f"Cannot read {slot}") from exc
        cap = p.pop("max_cost", None)
        action = {"type": op, "spec": p, "max_cost": cap}
    else:
        if op == "transform" and len(p) == 1:
            raise SessionError("Supply at least one transform")
        if "rotation" in p and math.hypot(*p["rotation"]) < 1e-5:
            raise SessionError("Zero quaternion")
        if "scale" in p and min(p["scale"]) <= 0:
            raise SessionError("Scale must be positive")
        if op == "link" and len({UUID(x) for x in p["objects"]}) != len(p["objects"]):
            raise SessionError("Duplicate link root")
        action = {"type": op, **p}
    if op != "inspect" and (op != "upload" or action["max_cost"] is not None) and not args.allow_edits:
        raise SessionError("edits_disabled")
    if len(json.dumps({"op": "creator", "action": action}).encode()) >= 4096:
        raise SessionError("Command exceeds the viewer pipe limit")
    return action


def execute(viewer, op, params):
    action = prepare(viewer.args, op, params)
    deadline = time.monotonic() + viewer.args.timeout
    viewer.ready(deadline)
    return viewer.request(deadline, "creator", action=action)


def unique_keys(pairs):
    if len(dict(pairs)) != len(pairs):
        raise SessionError("Duplicate manifest field")
    return dict(pairs)


def plan(args):
    try:
        data = json.loads(args.manifest.read_text(encoding="utf-8-sig"), object_pairs_hook=unique_keys)
    except (ValueError, OSError) as exc:
        raise SessionError(f"Invalid manifest file: {exc}") from exc
    if not isinstance(data, dict) or data.keys() - {"assets", "objects", "links", "camera"}:
        raise SessionError("Invalid manifest")
    assets, objects, links = (data.get(key, []) for key in ("assets", "objects", "links"))
    if not all(isinstance(group, list) for group in (assets, objects, links)) or not (assets or objects):
        raise SessionError("Expected assets or objects")
    names = {}

    def register(row, kind):
        ident = row.get("id") if isinstance(row, dict) else None
        if not isinstance(ident, str) or not re.fullmatch(r"[A-Za-z0-9_.-]+", ident) or ident in names:
            raise SessionError("Invalid or duplicate manifest ID")
        names[ident] = kind

    def reference(item, expected):
        if isinstance(item, str) and item.startswith("@"):
            if names.get(item[1:]) != expected:
                raise SessionError(f"Unknown or incompatible reference {item}")
            return "00000000-0000-0000-0000-000000000001"
        return item

    for row in assets:
        check(row, schema(dict(ASSET, id=FILE), "id", "kind", "path"), "assets")
        register(row, row["kind"])
        prepare(args, "upload", {k: v for k, v in row.items() if k != "id"})
    for row in objects:
        register(row, "object")
        if row.keys() - {"id", "item", "faces", *POSE} or not isinstance(row.get("faces", []), list):
            raise SessionError("Invalid object fields")
        check(reference(row.get("item"), "mesh"), ID, "object item")
        check(row.get("position"), XYZ, "object position")
        pose = {k: row[k] for k in row.keys() & POSE.keys()}
        check(pose, schema(POSE), "pose")
        if ("rotation" in pose and math.hypot(*pose["rotation"]) < 1e-5
                or "scale" in pose and min(pose["scale"]) <= 0):
            raise SessionError("Invalid object transform")
        seen = set()
        for face in row.get("faces", []):
            if not isinstance(face, dict):
                raise SessionError("Invalid face")
            check(dict(face, item=reference(face.get("item"), face.get("kind"))),
                  schema(FACE, *FACE), "face")
            key = (face["face"], face["kind"])
            if key in seen:
                raise SessionError("Duplicate face assignment")
            seen.add(key)
    linked = set()
    for group in links:
        if (not isinstance(group, list) or not 2 <= len(group) <= 96
                or any(not isinstance(k, str) or names.get(k) != "object" for k in group)
                or len(set(group)) != len(group) or linked.intersection(group)):
            raise SessionError("Links require distinct object IDs with the root first")
        linked.update(group)
    if "camera" in data or args.output:
        check(data.get("camera"), schema({"eye": XYZ, "target": XYZ}, "eye", "target"), "camera")
        if math.dist(data["camera"]["eye"], data["camera"]["target"]) < 0.01:
            raise SessionError("Invalid camera direction")
    return assets, objects, links, data.get("camera")


def deploy(viewer):
    args = viewer.args
    assets, objects, links, camera = plan(args)
    cap = args.max_cost
    journal = {"demo": args.demo, "assets": {}, "objects": {}, "links": [], "spent": 0, "quotes": {}}

    def item(value):
        return journal["assets"][value[1:]]["item"] if value.startswith("@") else value

    try:
        if objects:
            state = viewer.ready(time.monotonic() + args.timeout)
            if not state.get("region_size") or not state.get("prim_size"):
                raise SessionError("Region limits unavailable")
            width, height = state["region_size"]
            minimum, maximum = state["prim_size"]
            for row in objects:
                x, y, _ = row["position"]
                if not (0 <= x < width and 0 <= y < height):
                    raise SessionError(f"Outside region: {row['id']}")
                if any(not minimum <= n <= maximum for n in row.get("scale", [])):
                    raise SessionError(f"Invalid prim size: {row['id']}")
        for row in assets:
            params = {k: v for k, v in row.items() if k != "id"}
            quote = viewer.execute("upload", params)
            check(quote.get("cost"), MONEY, "quoted cost")
            journal["quotes"][row["id"]] = quote
        journal["cost"] = sum(q["cost"] for q in journal["quotes"].values())
        if cap is None:
            return dict(journal, ok=True, quote=True)
        if journal["cost"] > cap:
            raise SessionError("budget_exceeded")
        if camera:
            viewer.execute("camera", camera)
        for row in assets:
            ident = row["id"]
            params = {k: v for k, v in row.items() if k != "id"}
            params["max_cost"] = journal["quotes"][ident]["cost"]
            receipt = viewer.execute("upload", params)
            journal["assets"][ident] = receipt
            check(receipt.get("spent"), MONEY, "receipt cost")
            journal["spent"] += receipt["spent"]
            check(receipt.get("item"), ID, "inventory receipt")
        for row in objects:
            pos = row["position"]
            rez = viewer.execute("rez", {"item": item(row["item"]), "position": pos})
            journal["objects"][row["id"]] = rez
            ident = rez.get("object")
            check(ident, ID, "rezzed object")
            # A ray targets a surface. Set the exact origin explicitly after rez.
            pose = {k: row[k] for k in row.keys() & POSE.keys()}
            rez["transform"] = viewer.execute("transform", dict(pose, object=ident))
            rez["applied"] = []
            for face in row.get("faces", []):
                params = dict(face, object=ident, item=item(face["item"]))
                rez["applied"].append(viewer.execute("apply", params))
        for group in links:
            ids = [journal["objects"][ident]["object"] for ident in group]
            journal["links"].append(viewer.execute("link", {"objects": ids}))
        if args.output:
            shot = viewer.execute("capture", camera)
            journal["png"] = shot.pop("png")
            journal["width"], journal["height"] = shot["width"], shot["height"]
        return dict(journal, ok=True, quote=False)
    except SessionError as exc:
        if exc.details.get("spent"):
            journal["spent"] += exc.details["spent"]
        raise SessionError(str(exc), progress=journal, failed=exc.details) from exc
