//! Steam 27290467. Compare arranged sizes in the scroll presenter's own
//! coordinate system. A layout result does not imply unoccluded pixels.
use super::*;

pub(super) fn inside(visual: UiItemVisual, viewport: UiViewport) -> Result<bool> {
    match (visual, viewport) {
        (UiItemVisual::Unrealized, UiViewport::Unknown) => Ok(false),
        (UiItemVisual::Present(_), UiViewport::Inside) => Ok(true),
        (UiItemVisual::Present(_), UiViewport::Partial | UiViewport::Outside) => Ok(false),
        _ => Err(Error::Unavailable),
    }
}

pub(super) fn size(element: usize) -> Result<[f32; 2]> {
    // ck:1371 and ck:1367. A dirty element may retain its previous size.
    let raw = copy::<12>(element, 0x118)?;
    let size = [
        f32::from_le_bytes(raw[4..8].try_into().unwrap()),
        f32::from_le_bytes(raw[8..].try_into().unwrap()),
    ];
    if raw[0] & 8 == 0 || !size.iter().all(|&v| v.is_finite() && v > 0.) {
        return Err(Error::Unavailable);
    }
    Ok(size)
}

/// # Safety
/// Both elements belong to this locked traversal. The presenter must be
/// a verified visual ancestor of the container, or zero if none was found.
pub(in crate::player::inapi::ui) unsafe fn read(
    ui: &Ui,
    node: usize,
    presenter: usize,
) -> Result<UiViewport> {
    // GetIsVisible is effective, including hidden or collapsed ancestors.
    if !unsafe { ui.visible(node) } {
        return Ok(UiViewport::Hidden);
    }
    if presenter == 0 {
        return Ok(UiViewport::Unknown);
    }
    let bounds = size(node)?;
    let viewport = size(presenter)?;
    let mut matrix = [f32::NAN; 16];
    // ck:1366 and ck:1368. MS x64 passes this, Matrix4 result
    // storage and the live ancestor in RCX, RDX and R8 respectively.
    let transform: unsafe extern "C" fn(usize, *mut [f32; 16], usize) -> *mut [f32; 16] =
        unsafe { std::mem::transmute(ui.peer(0x4616fe0, 0x45fcbc0)) };
    let out = unsafe { transform(node, &mut matrix, presenter) };
    if !std::ptr::eq(out, &matrix) {
        return Err(Error::Unavailable);
    }
    Ok(classify(bounds, viewport, matrix))
}

fn classify([w, h]: [f32; 2], [width, height]: [f32; 2], m: [f32; 16]) -> UiViewport {
    // Reject rotations, perspective, mirroring and zero-area layouts.
    let [sx, 0., 0., 0., 0., sy, 0., 0., 0., 0., 1., 0., x, y, 0., 1.] = m else {
        return UiViewport::Unknown;
    };
    let right = x + w * sx;
    let bottom = y + h * sy;
    if ![w, h, width, height, sx, sy]
        .into_iter()
        .all(|v| v.is_finite() && v > 0.)
        || ![x, y, right, bottom].into_iter().all(f32::is_finite)
        || right <= x
        || bottom <= y
    {
        UiViewport::Unknown
    } else if right <= 0. || bottom <= 0. || x >= width || y >= height {
        UiViewport::Outside
    } else if x < 0. || y < 0. || right > width || bottom > height {
        UiViewport::Partial
    } else {
        UiViewport::Inside
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn layout_is_independent_of_recycling_and_clipping() {
        use UiViewport::*;
        let at = |x, y| {
            classify(
                [80., 40.],
                [80., 80.],
                [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., x, y, 0., 1.],
            )
        };
        assert_eq!(at(0., 40.), Inside);
        for (x, y) in [(0., 80.), (0., -40.), (-80., 0.), (80., 0.)] {
            assert_eq!(at(x, y), Outside);
        }
        for (x, y) in [(0., 40.1), (0., -0.1), (0.1, 0.), (-0.1, 0.)] {
            assert_eq!(at(x, y), Partial);
        }
        assert_eq!(at(0., f32::NAN), Unknown);
        let recycled = UiItemVisual::Present(Some(7));
        assert_eq!(inside(recycled, Inside), Ok(true));
        for state in [Outside, Partial] {
            assert_eq!(inside(recycled, state), Ok(false));
        }
        for state in [Unknown, Hidden] {
            assert_eq!(inside(recycled, state), Err(Error::Unavailable));
        }
        assert_eq!(
            inside(UiItemVisual::Unknown, Inside),
            Err(Error::Unavailable)
        );
    }
}
