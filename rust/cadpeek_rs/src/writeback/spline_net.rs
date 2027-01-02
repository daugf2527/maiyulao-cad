//! The control points the DXF writer gives the fit data of a spline, which it solves for in
//! absolute coordinates. Written to memory only.
use acadrust::{entities::Spline, CadDocument, DxfReader, DxfWriter, EntityType};

/// The fit data of `sp` alone, and the spline that a DXF holds once that is written and read.
/// The solve is the same each time, so a stored net the writer computed comes out again to the
/// last bit, however rough that solve is.
pub(crate) fn dxf_spline_from_fit(sp: &Spline) -> Option<(Spline, Spline)> {
    let mut fit = Spline::from_fit_points(sp.fit_points.clone());
    fit.degree = sp.degree;
    fit.flags = sp.flags.clone();
    fit.knot_parameterization = sp.knot_parameterization;
    (fit.begin_tangent, fit.end_tangent) = (sp.begin_tangent, sp.end_tangent);
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Spline(Box::new(fit.clone())))
        .ok()?;
    let bytes = DxfWriter::new(&doc).write_to_vec().ok()?;
    let reader = DxfReader::from_reader(std::io::Cursor::new(bytes)).ok()?;
    let written = reader.read().ok()?;
    let spline = written.entities().find_map(|e| match e {
        EntityType::Spline(s) => Some((**s).clone()),
        _ => None,
    })?;
    Some((fit, spline))
}
