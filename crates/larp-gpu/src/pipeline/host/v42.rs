//! V42 (moesuito-dev/porto#745): the wrong-depth-func control's pipeline.
//!
//! The V21b comparator's second-run control draws a compared call with a
//! pipeline that is the call's own except for its depth comparison, reversed
//! (`crate::v21b::wrong_depth_func`), so the comparator must report a
//! difference. Reached only under `LARP_V21B_COMPARE=1`, from inside a
//! compared run at phase 25's site (`crate::v21b_readback::before_call`).
//!
//! A child module of `pipeline::host`, so it reads the graphics state and the
//! title pipeline's shaders where they are kept, without widening their
//! visibility in larp's code. The variant is made on the recording thread
//! the first time it is asked for (one per title pipeline the site compares,
//! a handful in phase 25), and kept for the run.

use std::collections::HashMap;
use std::ffi::CString;
use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::{D3D12_COMPARISON_FUNC, D3D12_DEPTH_STENCIL_DESC, D3D12_INPUT_ELEMENT_DESC};
use windows::core::PCSTR;

use super::{GraphicsState, HostPipeline};
use crate::object::This;

/// `g` with its depth comparison `func`: every other field as it is (the
/// input layout's semantic names copied, and pointed at the copies).
fn with_depth_func(g: &GraphicsState, func: D3D12_COMPARISON_FUNC) -> GraphicsState {
    let names: Vec<CString> = g.names.clone();
    let inputs: Vec<D3D12_INPUT_ELEMENT_DESC> = g
        .inputs
        .iter()
        .zip(&names)
        .map(|(e, name)| D3D12_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(name.as_ptr().cast()),
            ..*e
        })
        .collect();
    GraphicsState {
        blend: g.blend,
        sample_mask: g.sample_mask,
        rasterizer: g.rasterizer,
        depth: D3D12_DEPTH_STENCIL_DESC {
            DepthFunc: func,
            ..g.depth
        },
        depth_bounds: g.depth_bounds,
        inputs,
        names,
        strip_cut: g.strip_cut,
        topology: g.topology,
        targets: g.targets,
        depth_format: g.depth_format,
        samples: g.samples,
    }
}

/// The host pipeline of title pipeline `this` with its depth comparison
/// reversed, made on first ask and kept for the run. `None` for a pipeline
/// without a kept graphics state, without the depth test, whose comparison
/// has no reverse, or that the host does not make (each asked once).
pub(crate) fn wrong_depth(this: This) -> Option<&'static HostPipeline> {
    if this.is_null() {
        return None;
    }
    let p = crate::pipeline::pipeline(this);
    let g = p.host.graphics.as_deref()?;
    if !g.depth.DepthEnable.as_bool() {
        return None;
    }
    let func = crate::v21b::wrong_depth_func(g.depth.DepthFunc.0)?;
    static MADE: Mutex<Option<HashMap<String, Option<&'static HostPipeline>>>> = Mutex::new(None);
    let key = p.host.key().to_owned();
    if let Some(made) = MADE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).get(&key) {
        return *made;
    }
    let variant = with_depth_func(g, D3D12_COMPARISON_FUNC(func));
    let made = HostPipeline::new(&p.shaders, Some(&variant), false).map(|h| -> &'static HostPipeline { Box::leak(Box::new(h)) });
    tracing::info!(
        made = made.is_some(),
        from = g.depth.DepthFunc.0,
        to = func,
        "v21b compare: wrong-depth-func control pipeline"
    );
    MADE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(key, made);
    made
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;
    use windows::Win32::Graphics::Direct3D12::{D3D12_COMPARISON_FUNC_GREATER, D3D12_COMPARISON_FUNC_LESS};

    #[test]
    fn the_variant_changes_the_depth_func_alone_and_owns_its_names() {
        let mut g = GraphicsState::default();
        g.set_input_layout(
            vec![CString::new("POSITION").unwrap(), CString::new("TEXCOORD").unwrap()],
            [[0, 6, 0, 0, 0, 0], [1, 16, 0, 12, 0, 0]],
        );
        assert_eq!(g.depth.DepthFunc, D3D12_COMPARISON_FUNC_LESS);
        let v = with_depth_func(&g, D3D12_COMPARISON_FUNC_GREATER);
        assert_eq!(v.depth.DepthFunc, D3D12_COMPARISON_FUNC_GREATER);
        // Everything else is the same state: only the comparison differs in
        // the description a pipeline is keyed by.
        let restored = with_depth_func(&v, D3D12_COMPARISON_FUNC_LESS);
        assert_eq!(restored.describe(), g.describe());
        assert_ne!(v.describe(), g.describe());
        // The names are the variant's own copies, and the elements point at them.
        drop(g);
        for (e, name) in v.inputs.iter().zip(&v.names) {
            assert_eq!(e.SemanticName.0, name.as_ptr().cast());
            // SAFETY: the variant's own CString.
            let text = unsafe { CStr::from_ptr(e.SemanticName.0.cast()) };
            assert!(matches!(text.to_str(), Ok("POSITION" | "TEXCOORD")));
        }
    }

    #[test]
    fn no_variant_for_a_null_pipeline() {
        assert!(wrong_depth(std::ptr::null()).is_none());
    }
}
