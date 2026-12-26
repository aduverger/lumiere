mod impact;
mod indexer;
mod quality;
mod scip;
mod worker;

#[expect(
    unused_imports,
    reason = "projection API surface consumed by PR 3 TUI integration"
)]
pub use impact::{
    ChangeKind, DiffLineSpans, EditKind, ImpactEdge, ImpactModel, ImpactSymbol, ImpactTier,
    SymbolChange, TierFileSlice, TierGroup,
};
#[expect(
    unused_imports,
    reason = "projection API surface consumed by PR 3 TUI integration"
)]
pub use indexer::{
    default_cache_root, ensure_indexer_available, load_or_index_snapshot, resolve_indexer,
    run_impact_job, scip_cache_path, CachedBeforeGraph, ChangedFileSnapshot, ImpactJob,
    IndexerError, IndexerSpec,
};
#[expect(
    unused_imports,
    reason = "projection API surface consumed by PR 3 TUI integration"
)]
pub use quality::{GraphErosion, SymbolQuality};
#[expect(
    unused_imports,
    reason = "projection API surface consumed by PR 3 TUI integration"
)]
pub use scip::{extract_call_graph, parse_scip_index, CallEdge, CallGraph, EdgeKind, SymbolKind};
#[expect(
    unused_imports,
    reason = "projection API surface consumed by PR 3 TUI integration"
)]
pub use worker::{ImpactUpdate, ImpactWorker};
