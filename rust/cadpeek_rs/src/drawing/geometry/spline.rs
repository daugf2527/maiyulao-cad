//! A snap references one continuous XY part. Keep the knot spans used
//! by scene analysis, never reinterpret display samples as editable edges.
use acadrust::entities::Spline;
use cad_kernel::curves::{trace_spline_xy_with_controls, SplineMap};
use kurbo::Point;

pub(in crate::drawing) struct Native(SplineMap);

impl Native {
    pub(in crate::drawing) fn new(sp: &Spline) -> Result<Self, String> {
        if sp.flags.closed
            || sp.flags.periodic
            || sp.control_points.is_empty()
            || sp
                .control_points
                .iter()
                .chain(&sp.fit_points)
                .any(|v| v.z != 0.)
        {
            return Err("expected open control-point XY SPLINE".into());
        }
        let (trace, _) = trace_spline_xy_with_controls(sp, std::convert::identity)?;
        let [part] = <[_; 1]>::try_from(trace.parts).map_err(|_| "expected continuous SPLINE")?;
        let map = part.parameters;
        if map.spans.is_empty() || map.metric_error.is_some() {
            return Err("invalid SPLINE parameterization".into());
        }
        Ok(Self(map))
    }

    pub(in crate::drawing) fn last(&self) -> usize {
        self.0.spans.len() - 1
    }

    pub(in crate::drawing) fn at(&self, i: usize, t: f64) -> Result<Point, String> {
        let span = self.0.spans.get(i).ok_or("invalid SPLINE span index")?;
        crate::scene_ir::spline_nodes::evaluate_span(span, t)
            .map(|[x, y]| Point::new(x, y))
            .ok_or_else(|| "unsupported SPLINE span or parameter".into())
    }

    pub(in crate::drawing) fn endpoints(&self) -> Result<(Point, Point), String> {
        Ok((self.at(0, 0.)?, self.at(self.last(), 1.)?))
    }
}
