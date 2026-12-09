pub mod common;
pub mod normalize;
pub mod target;

macro_rules! parity {
    ($spec:expr, $scenario:ident $(, $arg:ident)*) => {{
        let spec = $spec;
        let node = $crate::parity::target::NodeTarget::start(&spec).await;
        let node_result = $scenario(&node $(, &$arg)*).await;
        $crate::parity::target::assert_loopback_only(node.process_id());
        node.stop().await;
        let debrief = $crate::parity::target::DebriefTarget::start(&spec).await;
        let debrief_result = $scenario(&debrief $(, &$arg)*).await;
        $crate::parity::target::assert_loopback_only(debrief.process_id());
        debrief.stop().await;
        assert_eq!(node_result, debrief_result, "Node and stremio-debrief differ");
    }};
}

mod admin;
mod api;
mod playback;
mod prefetch;
mod streams;
