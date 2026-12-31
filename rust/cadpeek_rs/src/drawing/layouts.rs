//! Paper coordinates are millimetres. Model views retain native drawing units.
use super::{
    entities::{point, valid_label},
    schema::Sheet,
};
use acadrust::{entities::Viewport, objects::ObjectType, CadDocument, EntityType};

pub(super) fn create(doc: &mut CadDocument, sheets: Vec<Sheet>) -> Result<(), String> {
    let mut names = std::collections::HashSet::new();
    for s in sheets {
        let [w, h] = s.paper_mm;
        if s.plot_scale.as_deref().is_some_and(|scale| scale != "1:1") {
            return Err("paper plot_scale must be 1:1; set model scale on each viewport".into());
        }
        if !valid_label(&s.name)
            || s.name.eq_ignore_ascii_case("model")
            || !names.insert(s.name.to_lowercase())
            || w <= 0.
            || h <= 0.
            || s.viewports.is_empty()
        {
            return Err("invalid or duplicate sheet, paper size or empty viewports".into());
        }
        let existing = doc.objects.iter().find_map(|(k, o)| match o {
            ObjectType::Layout(l) if l.name == s.name => Some(*k),
            _ => None,
        });
        let key = match existing {
            Some(k) => k,
            None => doc.add_layout(&s.name).map_err(|e| e.to_string())?,
        };
        let Some(ObjectType::Layout(layout)) = doc.objects.get_mut(&key) else {
            return Err("missing paper layout".into());
        };
        layout.paper_width = w;
        layout.paper_height = h;
        layout.plot_paper_units = 1;
        layout.plot_type = 5;
        layout.plot_scale_type = 16;
        layout.plot_scale_numerator = 1.;
        layout.plot_scale_denominator = 1.;
        layout.plot_scale_factor = 1.;
        layout.plot_flags.scale_lineweights = false;
        layout.plot_flags.print_lineweights = s.plot_lineweights.unwrap_or(true);
        if let Some(style) = s.plot_style {
            if !valid_label(&style)
                || !matches!(
                    style.to_ascii_lowercase().rsplit_once('.'),
                    Some((_, "ctb" | "stb"))
                )
            {
                return Err("plot_style requires a CTB or STB filename".into());
            }
            layout.plot_style_sheet = style;
            layout.plot_flags.plot_plot_styles = true;
        }
        let [dx, dy] = s.plot_offset_mm.unwrap_or_default();
        layout.plot_origin_x = dx;
        layout.plot_origin_y = dy;
        layout.paper_size = format!("UserDefined ({w} x {h} MM)");
        layout.max_limits = (w, h);
        layout.min_limits = (0., 0.);
        layout.min_extents = (0., 0., 0.);
        layout.max_extents = (w, h, 0.);
        let overall = layout.viewport;
        let center = point([w / 2., h / 2.]);
        if let Some(EntityType::Viewport(v)) = doc.get_entity_mut(overall) {
            v.center = center;
            v.view_center = center;
            v.width = w;
            v.height = h;
            v.view_height = h;
        } else {
            let mut v = Viewport::with_size(center, w, h);
            v.id = 1;
            v.view_center = center;
            v.view_height = h;
            doc.add_entity_to_layout(EntityType::Viewport(Box::new(v)), &s.name)
                .map_err(|e| e.to_string())?;
        }
        for (i, view) in s.viewports.into_iter().enumerate() {
            let [x, y] = view.center;
            let [a, b] = view.size;
            let height = match (view.view_height, view.scale) {
                (Some(h), None) => h,
                (None, Some(n)) => {
                    b * n
                        / match doc.header.insertion_units {
                            4 => 1.,
                            5 => 10.,
                            6 => 1000.,
                            1 => 25.4,
                            2 => 304.8,
                            _ => return Err("unknown model units".into()),
                        }
                }
                _ => return Err("viewport needs exactly one of scale or view_height".into()),
            };
            if a <= 0.
                || b <= 0.
                || height <= 0.
                || !height.is_finite()
                || x < a / 2.
                || x + a / 2. > w
                || y < b / 2.
                || y + b / 2. > h
                || x + dx < a / 2.
                || x + dx + a / 2. > w
                || y + dy < b / 2.
                || y + dy + b / 2. > h
                || !(b / height).is_finite()
            {
                return Err(
                    "viewport needs positive size and view height, fully inside paper".into(),
                );
            }
            let mut v = Viewport::with_size(point(view.center), a, b);
            v.id = (i + 2) as i16;
            v.view_center = point(view.view_center);
            v.view_height = height;
            v.custom_scale = b / height;
            if view.locked {
                v.lock();
            }
            doc.add_entity_to_layout(EntityType::Viewport(Box::new(v)), &s.name)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
