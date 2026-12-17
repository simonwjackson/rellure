use comics_rpc::{RpcPanelBox as Box2d, RpcPanels};

fn padded([x, y, w, h]: [f32; 4], width: f32, height: f32) -> Box2d {
    const PAD: f32 = 0.006;
    let left = (x / width - PAD).max(0.0);
    let top = (y / height - PAD).max(0.0);
    Box2d {
        x: left,
        y: top,
        w: ((x + w) / width + PAD).min(1.0) - left,
        h: ((y + h) / height + PAD).min(1.0) - top,
    }
}

fn overlap(a: Box2d, b: Box2d) -> f32 {
    let width = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
    let height = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
    width.max(0.0) * height.max(0.0)
}

fn classify(detections: &[(Box2d, f32)]) -> RpcPanels {
    let boxes: Vec<_> = detections
        .iter()
        .copied()
        .filter(|&(b, score)| {
            b.w > 0.0
                && b.h > 0.0
                && !detections
                    .iter()
                    .any(|&(other, s)| s > score && overlap(b, other) >= 0.7 * b.w * b.h)
        })
        .map(|(b, _)| b)
        .collect();
    if !(1..=8).contains(&boxes.len()) {
        return RpcPanels::NotTrusted;
    }

    // Sample the union at the same cell centres as make-panels, not the sum of areas.
    let mut hits = 0;
    for row in 0..180 {
        let y = (row as f32 + 0.5) / 180.0;
        for col in 0..120 {
            let x = (col as f32 + 0.5) / 120.0;
            if boxes
                .iter()
                .any(|b| b.x <= x && x <= b.x + b.w && b.y <= y && y <= b.y + b.h)
            {
                hits += 1;
            }
        }
    }
    if hits * 100 >= 65 * 120 * 180 {
        RpcPanels::Trusted(boxes)
    } else {
        RpcPanels::NotTrusted
    }
}

#[cfg(feature = "panels")]
mod worker;
#[cfg(feature = "panels")]
pub(super) use worker::Worker;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_and_count_limits() {
        let strip = |w| {
            (
                Box2d {
                    x: 0.,
                    y: 0.,
                    w,
                    h: 1.,
                },
                1.,
            )
        };
        assert!(matches!(classify(&[]), RpcPanels::NotTrusted));
        assert!(matches!(classify(&[strip(0.64); 2]), RpcPanels::NotTrusted));
        assert!(matches!(classify(&[strip(0.65)]), RpcPanels::Trusted(_)));
        assert!(matches!(classify(&[strip(0.66)]), RpcPanels::Trusted(_)));
        assert!(matches!(classify(&[strip(1.); 9]), RpcPanels::NotTrusted));
    }

    #[test]
    fn padding_and_duplicate_removal_preserve_order() {
        let left = padded([0., 0., 500., 1000.], 1000., 1000.);
        assert_eq!(left.w, 0.506);
        let right = padded([500., 0., 500., 1000.], 1000., 1000.);
        let duplicate = padded([20., 100., 200., 600.], 1000., 1000.);
        let RpcPanels::Trusted(boxes) = classify(&[(duplicate, 0.6), (left, 0.8), (right, 0.9)])
        else {
            panic!()
        };
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes[0].x, 0.);
        assert_eq!(boxes[1].x + boxes[1].w, 1.);
    }

    #[cfg(not(feature = "panels"))]
    #[test]
    fn disabled_ignores_even_previously_analysed_pages() {
        let page:crate::model::Page = serde_json::from_value(serde_json::json!({"page":1,"sourcePage":1,"width":1,"height":1,"aspect":1,"src":"page.jpg","panels":{"status":"notTrusted"}})).unwrap();
        assert!(matches!(
            comics_rpc::RpcPage::from(page).panels,
            RpcPanels::NotAnalysed
        ));
    }
}
