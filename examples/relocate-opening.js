// cad_eval example for the south opening in examples/apartment.json, in Model mm.
// Invoke with a fresh output path. Keep the template-specific selection policy
// here, separate from the generic native stretch_rect_edge operation.
function requireOne(items, label) {
  if (items.length !== 1) throw new Error(label + ": expected one match, got " + items.length);
  return items[0];
}

function complete(result) {
  if (!result.ok || result.truncated || result.degraded || result.invalid_entities_skipped ||
      result.depth_truncated_count || result.cycle_refs_count) throw new Error("Incomplete selection");
  return result;
}

function moveOpening(request) {
  const doc = cad.open(request.source, {layout:"Model"});
  const model = doc.summary();
  if (model.layout !== "Model" || model.insunits_code !== 4 || !Number.isFinite(request.dx) || !request.dx)
    throw new Error("Requires Model space, millimeters and nonzero displacement");
  // Bounded, native Model selection. Never re-import exploded block members.
  const selection = complete(doc.query({layer:request.wallLayer,include_hidden:true,
    include_occluded:true,include_points:true}));
  if (selection.entities.some(e => e.insert_handle_path || e.source_document_id !== 0 ||
      e.space !== "Model" || e.etype !== "LINE" && e.etype !== "LWPOLYLINE"))
    throw new Error("Unsupported wall member");
  const walls = selection.entities;
  const boxes = walls.filter(e => e.etype === "LWPOLYLINE" && e.closed && e.points.length === 4)
    .map(e => ({id:e.handle_hex,x0:e.bbox[0],x1:e.bbox[2],y0:e.bbox[1],y1:e.bbox[3]}));
  const south = boxes.reduce((v,b) => Math.min(v,b.y0), Infinity);
  const run = boxes.filter(b => b.y0 === south);
  const candidates = complete(doc.query({instances:true, block:request.block, include_hidden:true, include_occluded:true})).instances;
  const door = requireOne(candidates.filter(e => run.some(b => b.y1 === e.y) &&
    (!request.target || e.handle_hex === request.target)), "South door");
  if (door.insert_handle_path.length !== 1 || door.source_document_id !== 0 ||
      door.is_dynamic_block || door.space !== "Model" || door.rotation_deg !== 0 ||
      door.scale_x !== 1 || door.scale_y !== 1) throw new Error("Unsupported door transform or owner");
  const x = door.x, y = door.y, end = door.bbox[2];
  const belongs = e => e.insert_handle_path && e.insert_handle_path.length === 1 &&
    e.insert_handle_path[0] === door.handle_hex;
  const left = requireOne(run.filter(b => b.x1 === x && b.y1 === y), "Left jamb");
  const right = requireOne(run.filter(b => b.x0 === end && b.y1 === y), "Right jamb");
  if (!(x + request.dx > left.x0 && end + request.dx < right.x1))
    throw new Error("Displacement crosses the next opening or consumes a wall");
  const ops = [{op:"move",handle_hex:door.handle_hex,delta:[request.dx,0]}];
  function stretch(box, edge) {
    const destination = edge + request.dx;
    ops.push({op:"stretch_rect_edge",handle_hex:box.id,axis:"x",edge,destination});
    const levels = [];
    for (const e of walls) {
      if (e.etype !== "LINE") continue;
      const start = e.points[0], endPoint = e.points[1];
      if (start[1] !== endPoint[1] || start[1] <= south || start[1] >= y) continue;
      if (Math.min(start[0],endPoint[0]) !== box.x0 || Math.max(start[0],endPoint[0]) !== box.x1) continue;
      const change = {op:"set",handle_hex:e.handle_hex};
      change[start[0] === edge ? "from" : "to"] = [destination,start[1]];
      ops.push(change);
      levels.push(start[1]);
    }
    return levels.sort((a,b) => a-b);
  }
  const a = stretch(left,x), b = stretch(right,end);
  if (a.length !== b.length || a.some((v,i) => v !== b[i] || (i && v === a[i-1])))
    throw new Error("Unmatched wall detail");
  const modified = ops.map(op => op.handle_hex);
  const swept = [Math.min(x,x+request.dx),south,Math.max(end,end+request.dx),door.bbox[3]];
  const hits = complete(doc.query({bbox:swept, include_hidden:true, include_occluded:true, include_points:true})).entities;
  const arc = requireOne(hits.filter(e => belongs(e) && e.etype === "ARC"), "Door swing");
  if (arc.bbox[0] !== x || arc.bbox[1] !== y || arc.bbox[2] !== end ||
      arc.bbox[3] !== y + (end-x) || arc.bbox[3] !== door.bbox[3])
    throw new Error("Door swing does not span the opening");
  for (const e of hits) {
    if (belongs(e) || (!e.insert_handle_path && modified.includes(e.handle_hex))) continue;
    const r = e.bbox;
    // The sample's AREA outline encloses the whole apartment. Overall
    // dimensions may touch the exterior baseline from below.
    if (e.layer === request.outlineLayer && e.etype === "LWPOLYLINE" && e.closed &&
        !e.insert_handle_path && r[0] < swept[0] && r[2] > swept[2] && r[1] === south &&
        r[3] > swept[3] && e.points.length === 4 &&
        e.points.every((p,i) => {
          const next = e.points[(i+1) % e.points.length];
          return (p[0] === r[0] || p[0] === r[2]) && (p[1] === r[1] || p[1] === r[3]) &&
            (p[0] === next[0]) !== (p[1] === next[1]);
        })) continue;
    if (e.etype === "DIMENSION" && r[3] <= south &&
        [r[0],r[2]].every(v => v < swept[0] || v > swept[2])) continue;
    throw new Error("Unresolved obstruction or dependency: " + e.handle_hex);
  }
  const tx = {snapshot_version:doc.snapshotVersion(), operations:ops, allow_lossy:false,
    expected_changes:{modified}, dry_run:!!request.preview};
  return {before:[x,end], after:[x+request.dx,end+request.dx], interior:a, operations:ops,
    receipt:cad.edit(request.source,tx,request.out)};
}
return moveOpening({source:"source.dwg",out:"moved.dwg",dx:300,
  block:"Door900",wallLayer:"WALL",outlineLayer:"AREA"});
