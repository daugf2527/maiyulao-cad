//! DIMCENTER: plain lines through the center of a circle or arc.
use super::{
    batch::Batch,
    geometry::coords,
    path::Path,
    schema::{Item, Point, Shape},
};
use crate::CadError;
use acadrust::{CadDocument, Handle};
use serde_json::{json, Value};

/// Two mark lines and four center lines.
pub(super) const MAX_LINES: usize = 6;
/// The two mark lines, which every center mark draws.
const MIN_LINES: usize = 2;

/// The Model objects one request adds, as far as its own fields tell before it is
/// resolved: exact for a center mark that gives `size` and `radius`, else the fewest
/// it can add. A request never adds fewer, so this never rejects what `save` accepts.
pub(super) fn planned_objects(raw: &Value) -> usize {
    if raw.get("type").and_then(Value::as_str) != Some("center_mark") {
        return 1;
    }
    let size = raw.get("size").and_then(Value::as_f64);
    let radius = raw.get("radius").and_then(Value::as_f64);
    match (size, radius) {
        (Some(size), Some(radius))
            if size < 0. && radius.is_finite() && has_center_lines(radius, -size) =>
        {
            MAX_LINES
        }
        _ => MIN_LINES,
    }
}

/// The Model objects `add_items` adds for a resolved request.
pub(super) fn object_count(doc: &CadDocument, item: &Item) -> Result<usize, CadError> {
    let Shape::CenterMark { center, radius, size, style } = &item.shape else {
        return Ok(1);
    };
    Ok(segments(doc, *center, *radius, *size, style.as_deref().unwrap_or("Standard"))?.len())
}

/// A circle no larger than the mark has no room for center lines.
fn has_center_lines(radius: f64, mark: f64) -> bool {
    radius > mark
}

/// Take `center` and `radius` from the circle or arc that `of` names.
pub(super) fn resolve(doc: &CadDocument, batch: &Batch, raw: &mut Value) -> Result<(), CadError> {
    let obj = raw.as_object_mut().ok_or_else(|| CadError::invalid_args("missing center mark"))?;
    let Some(key) = obj.remove("of") else {
        return Ok(());
    };
    if obj.contains_key("center") || obj.contains_key("radius") {
        return Err(CadError::invalid_args("use of or center and radius, not both"));
    }
    let key = key.as_str().ok_or_else(|| CadError::invalid_args("expected curve reference"))?;
    let path = batch
        .source(doc, key)
        .and_then(Path::new)
        .map_err(CadError::invalid_args)?;
    let [span] = path.spans.as_slice() else {
        return Err(CadError::invalid_args("expected one span"));
    };
    let arc = span.arc.ok_or_else(|| CadError::invalid_args("expected circular source"))?;
    obj.insert("center".into(), json!(coords(arc.center)));
    obj.insert("radius".into(), json!(arc.radii.x));
    Ok(())
}

/// Add one request. A center mark is several lines; the others are one object.
pub(super) fn add_items(
    doc: &mut CadDocument,
    item: Item,
    owner: Option<Handle>,
    index: usize,
) -> Result<Vec<Handle>, CadError> {
    let add = |doc: &mut CadDocument, item| {
        super::entities::add_item(doc, item, owner, index).map_err(CadError::invalid_args)
    };
    let Shape::CenterMark { center, radius, size, style } = &item.shape else {
        return add(doc, item).map(|h| vec![h]);
    };
    let style = style.as_deref().unwrap_or("Standard");
    segments(doc, *center, *radius, *size, style)?
        .into_iter()
        .map(|[from, to]| {
            let line = Item {
                layer: item.layer.clone(),
                lineweight: item.lineweight.clone(),
                color: item.color.clone(),
                linetype: item.linetype.clone(),
                transparency: item.transparency.clone(),
                linetype_scale: item.linetype_scale,
                shape: Shape::Line { from, to },
            };
            add(doc, line)
        })
        .collect()
}

/// The segments of a center mark. `size` is DIMCEN on the drawing: positive
/// draws the mark, negative adds center lines that pass the circle by as much.
pub(super) fn segments(
    doc: &CadDocument,
    center: Point,
    radius: Option<f64>,
    size: Option<f64>,
    style: &str,
) -> Result<Vec<[Point; 2]>, CadError> {
    let style = doc.dim_styles.get(style).ok_or_else(|| CadError::invalid_args("missing dimension style"))?;
    let size = size.unwrap_or(style.dimcen * super::dimensions::dimension_scale(style));
    if !center.iter().all(|v| v.is_finite()) || !size.is_finite() {
        return Err(CadError::invalid_args("center mark values must be finite"));
    }
    if radius.is_some_and(|r| !(r.is_finite() && r > 0.)) {
        return Err(CadError::invalid_args("center mark radius must be positive"));
    }
    if size == 0. {
        return Err(CadError::invalid_args("center mark size is 0: set size or the style's DIMCEN"));
    }
    let [x, y] = center;
    let mark = size.abs();
    let mut lines = vec![[[x - mark, y], [x + mark, y]], [[x, y - mark], [x, y + mark]]];
    if size < 0. {
        let radius = radius.ok_or_else(|| CadError::invalid_args("center lines need the radius"))?;
        if has_center_lines(radius, mark) {
            let (near, far) = (2. * mark, radius + mark);
            for [dx, dy] in [[1., 0.], [-1., 0.], [0., 1.], [0., -1.]] {
                lines.push([[x + dx * near, y + dy * near], [x + dx * far, y + dy * far]]);
            }
        }
    }
    if lines.iter().flatten().flatten().any(|v| !v.is_finite()) {
        return Err(CadError::invalid_args("center mark is out of range"));
    }
    Ok(lines)
}
