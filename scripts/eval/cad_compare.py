"""A fragment is recovered only when present in the export and in a verified copy."""

import json
import re

from cad_repro import CODES


def load_run(folder):
    run = json.loads((folder / "run.json").read_text(encoding="utf-8"))
    if run["schema"] != 1 or run["complete"] is not True or not run["files"]:
        raise ValueError("Incomplete or incompatible baseline")
    if any(not re.fullmatch("[a-f0-9]{64}", key) for key in run["files"]):
        raise ValueError("Invalid source digest")
    return run["files"]


def diff_parts(before, after):
    a, b = before["parts"], after["parts"]
    lost = {k for k, v in a.items() if not v[1]}
    missing = {k for k, v in b.items() if not v[1]}
    common = a.keys() & b.keys()
    recovered = {k for k in lost & common if b[k][1] and b[k][2]}
    return {
        "lost_paint": sorted(a.keys() - b.keys()),
        "new_paint": sorted(b.keys() - a.keys()),
        "new_missing": sorted(missing - lost),
        "persistent": len(missing & lost),
        "returned": sorted(recovered),
        "ambiguous_return": sorted((lost & common) - missing - recovered),
        "changed_paint": sorted(k for k in common if a[k][0] != b[k][0]),
        "changed_output": sorted(
            k
            for k in common
            if k not in lost and k not in missing and a[k][1:] != b[k][1:]
        ),
        "geometry_changed": sorted(
            k for k, v in before["geometry"].items() if after["geometry"].get(k) != v
        ),
    }


def check_controls(old, new, delta):
    results = {}
    for case in old["cases"]:
        if not case["confirmed"]:
            continue
        signal = case["signal"]
        result = new["replay"][signal]
        key = "/".join(map(str, case["key"]))
        solid, original = result["solid"], result["original"]
        if not solid["returned"] or any(solid[k] for k in CODES.values()):
            state = "invalid_control"
        elif original["returned"] and not any(original[k] for k in CODES.values()):
            state = "identity_restored" if key in delta["returned"] else "isolated_only"
        elif result == case["checks"] and key not in (
            delta["returned"] + delta["lost_paint"] + delta["ambiguous_return"]
        ):
            state = "reproduced"
        else:
            state = "changed_failure"
        results[signal] = state
    return results


def compare(previous, current, base, root):
    changes = {}
    for key in sorted(previous.keys() | current.keys()):
        a, b = previous.get(key), current.get(key)
        if not a or not b:
            changes[key] = {"incomplete": True, "reason": "added" if b else "not_run"}
            continue
        diff = {"incomplete": bool(a["errors"] or b["errors"]), "review": []}
        changes[key] = diff
        if diff["incomplete"]:
            diff["errors"] = [sorted(a["errors"]), sorted(b["errors"])]
        paths = [p / key / "parts.json" for p in (base, root)]
        if any(set(x["errors"]) & {"input", "audit", "import"} for x in (a, b)):
            continue
        delta = diff_parts(*(json.loads(p.read_text(encoding="utf-8")) for p in paths))
        diff.update(delta)
        review = diff["review"]
        review.extend(
            k for k, v in delta.items() if k not in ("persistent", "returned") and v
        )
        for field in ("measure", "warnings", "fonts", "unsupported"):
            if a.get(field) != b.get(field):
                review.append(field)
        for field in (
            "unassigned_outputs",
            "missing_pdf_mark",
            "empty_span",
            "indexed_without_mark",
            "not_in_origin_index",
            "repeated_mark",
            "import_without_mark",
            "unmarked_paint_ops",
        ):
            if a["summary"].get(field) != b["summary"].get(field):
                review.append(field)
        if "replay" not in b["errors"]:
            diff["controls"] = check_controls(a, b, delta)
            if any(
                v not in ("identity_restored", "reproduced")
                for v in diff["controls"].values()
            ):
                review.append("controls")
        old, new = a["conversion"], b["conversion"]
        if (not delta["returned"] and old != new) or (
            old["scale_source"] != new["scale_source"]
            or any(new[k] > old[k] for k in (*CODES.values(), "unattributed_entities"))
        ):
            review.append("conversion")
    return changes
