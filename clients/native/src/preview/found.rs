//! What panel detection found on the pages of the preview bundle: three
//! comics of six pages. Generated from the prototype's panels fixture
//! (panel-detect 0.1.0 through make-panels). Data, not code: do not edit.

/// One page: its cover rule, an untrusted detection, or its panels in
/// reading order as [x, y, w, h] shares of the page.
pub enum Found {
    Cover,
    Untrusted,
    Panels(&'static [[f32; 4]]),
}

#[rustfmt::skip]
pub const FOUND: [[Found; 6]; 3] = [
    [
        Found::Cover,
        Found::Untrusted,
        Found::Untrusted,
        Found::Untrusted,
        Found::Panels(&[[0., 0., 1., 0.1597], [0.0315, 0.1412, 0.8985, 0.1355], [0.0553, 0.2746, 0.8940, 0.1330], [0.0248, 0.4051, 0.9548, 0.1410], [0.0286, 0.5085, 0.9507, 0.4675]]),
        Found::Panels(&[[0.0308, 0.0231, 0.5160, 0.3307], [0.5008, 0.0234, 0.4718, 0.3393], [0., 0.2004, 1., 0.4967], [0.0317, 0.5880, 0.1765, 0.3879], [0.1906, 0.5646, 0.8094, 0.4114]]),
    ],
    [
        Found::Cover,
        Found::Untrusted,
        Found::Untrusted,
        Found::Panels(&[[0., 0.0177, 0.9788, 0.1693], [0.0219, 0.1814, 0.9781, 0.2137], [0., 0.3654, 1., 0.4644], [0.0522, 0.8129, 0.9256, 0.1678]]),
        Found::Panels(&[[0.0331, 0.0273, 0.3243, 0.4315], [0.2769, 0.0267, 0.3503, 0.3640], [0.5443, 0.0288, 0.4295, 0.3015], [0., 0.2254, 1., 0.7746]]),
        Found::Panels(&[[0.0052, 0., 0.9948, 0.2723], [0.0531, 0.1891, 0.8933, 0.2248], [0.0533, 0.3469, 0.9243, 0.2673], [0.0539, 0.6140, 0.3884, 0.3407], [0.2166, 0.6143, 0.7621, 0.3857], [0.5868, 0.6144, 0.3922, 0.3395]]),
    ],
    [
        Found::Cover,
        Found::Untrusted,
        Found::Untrusted,
        Found::Panels(&[[0.0469, 0.0523, 0.8972, 0.2083], [0.0473, 0.2556, 0.8992, 0.2836], [0.0465, 0.5349, 0.8997, 0.4107]]),
        Found::Panels(&[[0.0575, 0.0499, 0.8797, 0.2265], [0.0636, 0.2824, 0.5622, 0.3169], [0.0538, 0.5904, 0.8792, 0.3529]]),
        Found::Panels(&[[0.0489, 0.0516, 0.8987, 0.2320], [0.0478, 0.2764, 0.4470, 0.3978], [0.4951, 0.2785, 0.4518, 0.3955], [0.0447, 0.6683, 0.9023, 0.2772]]),
    ],
];
