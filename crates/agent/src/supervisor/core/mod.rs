// The inherent `Agents` methods, split by topic; spliced into `supervisor` by an
// `include!` from the root so every method keeps its module and visibility.

include!("actor.rs");
include!("approvals.rs");
include!("catalog_live.rs");
include!("children.rs");
include!("children_stop.rs");
include!("delivery.rs");
include!("desks.rs");
include!("jobs.rs");
include!("lifecycle.rs");
include!("peers.rs");
include!("peers_delivery.rs");
include!("providers.rs");
include!("role_models.rs");
include!("roster.rs");
include!("routing.rs");
include!("sessions.rs");
include!("shared.rs");
include!("skill_ops.rs");
include!("turns.rs");
include!("waits.rs");
