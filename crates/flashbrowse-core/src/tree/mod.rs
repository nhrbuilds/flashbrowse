//! AXTree compression pipeline (`compress` → `render`).

pub mod action_ids;
pub mod compressor;
pub mod formatter;
pub mod node;
pub(crate) mod outline;
pub mod search;
pub mod snapshot;

pub use action_ids::{
    highest_local_id, shift_action_ids, shift_node_ids, ActionIdError, ActionIdSpace,
    ActionIdSpaceState, ActionSpaceSnapshot, DocumentKeyer, DocumentKeyerState,
};
pub use compressor::{
    compress, compress_with_options, dedupe_from_env, dedupe_from_value, default_dedupe,
    set_default_dedupe, CompressOptions,
};
pub use formatter::{
    parse_compact_header, render, render_nested, render_nested_with_options, render_with_options,
    unescape_name, RenderedTree,
};
pub use node::{ActionMap, InlineActionRef, SemanticNode};
pub use search::{search_tree, InvalidPattern, SearchHit, SearchOptions, SearchResults};
pub use snapshot::{
    parse_section_handle, GeometryMap, NodeBox, SnapshotMeta, SnapshotOptions, TreeFormat,
    MAX_GEOMETRY_BOXES,
};
