//! AXTree compression pipeline (`compress` → `render`).

pub mod compressor;
pub mod formatter;
pub mod node;
pub mod search;
pub mod snapshot;

pub use compressor::{compress, compress_with_options, CompressOptions};
pub use formatter::{
    render, render_nested, render_nested_with_options, render_with_options, RenderedTree,
};
pub use node::{ActionMap, SemanticNode};
pub use search::{search_tree, InvalidPattern, SearchHit, SearchOptions, SearchResults};
pub use snapshot::{GeometryMap, NodeBox, SnapshotMeta, SnapshotOptions, MAX_GEOMETRY_BOXES};
