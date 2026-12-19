//! Sidebar pin customization dialog for Decks (`components/decks/DeckPinDialog.tsx` + `DeckPinIcons.ts`).
//!
//! Owned by lane `deck-view`.

use rune::{Color, Cursor, Cx, El, GridTrack, ScrollSpec, TextEdit, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::new_chat::pickers::project_style::{
    PROJECT_COLOR_KEYS, ProjectColorKey, resolve_color_key,
};
use crate::sidebar::pinned_decks::DEFAULT_DECK_PIN_ICON;
use crate::theme::{radius, text_px, text_sm, text_xs, tok, weight};
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DialogFooterProps, DialogProps,
    InputProps, button_with, dialog_description, dialog_footer, dialog_header, dialog_title,
    dialog_with, input_with, tooltip,
};
use crate::wire::methods;
use crate::wire::types::{DeckPin, DeckSummary};

pub struct DeckPinIconEntry {
    pub key: &'static str,
    pub label: &'static str,
    pub keywords: &'static [&'static str],
}

/// Curated Lucide icon catalog matching `DECK_PIN_ICONS` in `DeckPinIcons.ts`.
pub const DECK_PIN_ICONS: &[DeckPinIconEntry] = &[
    // Dashboards, charts & metrics
    DeckPinIconEntry { key: "layout-dashboard", label: "Dashboard", keywords: &["deck", "grid", "panel", "overview", "home"] },
    DeckPinIconEntry { key: "activity", label: "Activity", keywords: &["pulse", "health", "telemetry", "live", "monitor", "heartbeat"] },
    DeckPinIconEntry { key: "gauge", label: "Gauge", keywords: &["speed", "meter", "performance", "kpi", "score", "latency"] },
    DeckPinIconEntry { key: "chart-line", label: "Line chart", keywords: &["trend", "analytics", "graph", "metrics", "timeseries"] },
    DeckPinIconEntry { key: "chart-bar", label: "Bar chart", keywords: &["stats", "analytics", "histogram", "metrics"] },
    DeckPinIconEntry { key: "chart-column", label: "Column chart", keywords: &["costs", "spend", "analytics", "metrics"] },
    DeckPinIconEntry { key: "chart-area", label: "Area chart", keywords: &["trend", "volume", "analytics", "graph"] },
    DeckPinIconEntry { key: "chart-pie", label: "Pie chart", keywords: &["share", "breakdown", "ratio", "analytics"] },
    DeckPinIconEntry { key: "chart-candlestick", label: "Candlestick", keywords: &["trading", "stocks", "finance", "market", "crypto"] },
    DeckPinIconEntry { key: "trending-up", label: "Trending up", keywords: &["growth", "profit", "revenue", "increase", "bull"] },
    DeckPinIconEntry { key: "trending-down", label: "Trending down", keywords: &["drop", "decline", "loss", "bear"] },
    DeckPinIconEntry { key: "table", label: "Table", keywords: &["grid", "spreadsheet", "rows", "data"] },
    DeckPinIconEntry { key: "file-spreadsheet", label: "Spreadsheet", keywords: &["csv", "excel", "sheet", "report", "finance"] },
    DeckPinIconEntry { key: "grid-2x2", label: "Grid", keywords: &["matrix", "layout", "tiles", "overview"] },
    DeckPinIconEntry { key: "layers", label: "Layers", keywords: &["deck", "stack", "levels"] },
    DeckPinIconEntry { key: "presentation", label: "Presentation", keywords: &["slides", "board", "report", "exec"] },
    DeckPinIconEntry { key: "percent", label: "Percent", keywords: &["rate", "margin", "ratio", "discount"] },
    DeckPinIconEntry { key: "target", label: "Target", keywords: &["goal", "okr", "kpi", "aim", "focus"] },
    // Engineering, infra & ops
    DeckPinIconEntry { key: "server", label: "Server", keywords: &["host", "backend", "infra", "node", "datacenter", "ops"] },
    DeckPinIconEntry { key: "database", label: "Database", keywords: &["sql", "postgres", "storage", "warehouse", "data"] },
    DeckPinIconEntry { key: "cpu", label: "CPU", keywords: &["compute", "processor", "hardware", "gpu", "ml"] },
    DeckPinIconEntry { key: "hard-drive", label: "Hard drive", keywords: &["disk", "storage", "volume", "backup"] },
    DeckPinIconEntry { key: "memory-stick", label: "Memory", keywords: &["ram", "cache", "hardware"] },
    DeckPinIconEntry { key: "cloud", label: "Cloud", keywords: &["aws", "gcp", "azure", "infra", "deploy"] },
    DeckPinIconEntry { key: "cloud-lightning", label: "Cloud outage", keywords: &["incident", "storm", "alert", "cloud"] },
    DeckPinIconEntry { key: "container", label: "Container", keywords: &["docker", "k8s", "kubernetes", "pod", "deploy"] },
    DeckPinIconEntry { key: "network", label: "Network", keywords: &["mesh", "cluster", "topology", "nodes"] },
    DeckPinIconEntry { key: "wifi", label: "Wi-Fi", keywords: &["wireless", "internet", "connection", "signal"] },
    DeckPinIconEntry { key: "signal", label: "Signal", keywords: &["uptime", "status", "bars", "network"] },
    DeckPinIconEntry { key: "radio", label: "Radio", keywords: &["stream", "broadcast", "live", "telemetry", "feed"] },
    DeckPinIconEntry { key: "radar", label: "Radar", keywords: &["scan", "watch", "monitor", "release", "detect"] },
    DeckPinIconEntry { key: "webhook", label: "Webhook", keywords: &["api", "event", "trigger", "integration"] },
    DeckPinIconEntry { key: "workflow", label: "Workflow", keywords: &["pipeline", "ci", "automation", "dag", "etl"] },
    DeckPinIconEntry { key: "plug", label: "Plug", keywords: &["mcp", "connector", "integration", "api", "plugin"] },
    DeckPinIconEntry { key: "terminal", label: "Terminal", keywords: &["cli", "shell", "bash", "console", "ssh"] },
    DeckPinIconEntry { key: "code", label: "Code", keywords: &["dev", "engineering", "software", "programming"] },
    DeckPinIconEntry { key: "code-2", label: "Code tags", keywords: &["script", "dev", "source", "html"] },
    DeckPinIconEntry { key: "file-code-2", label: "Source file", keywords: &["code", "script", "repo"] },
    DeckPinIconEntry { key: "binary", label: "Binary", keywords: &["data", "bits", "low-level", "system"] },
    DeckPinIconEntry { key: "git-branch", label: "Git branch", keywords: &["vcs", "github", "repo", "deploy"] },
    DeckPinIconEntry { key: "git-pull-request", label: "Pull request", keywords: &["pr", "review", "github", "merge"] },
    DeckPinIconEntry { key: "git-commit-horizontal", label: "Git commit", keywords: &["changelog", "release", "history"] },
    DeckPinIconEntry { key: "bug", label: "Bug", keywords: &["issue", "error", "debug", "sentry", "triage"] },
    DeckPinIconEntry { key: "wrench", label: "Wrench", keywords: &["tools", "maintenance", "fix", "ops"] },
    DeckPinIconEntry { key: "hammer", label: "Hammer", keywords: &["build", "ci", "compile", "forge"] },
    DeckPinIconEntry { key: "settings", label: "Settings", keywords: &["config", "gear", "system", "preferences"] },
    DeckPinIconEntry { key: "sliders-horizontal", label: "Sliders", keywords: &["controls", "tuning", "params", "config"] },
    DeckPinIconEntry { key: "blocks", label: "Blocks", keywords: &["modules", "components", "architecture"] },
    DeckPinIconEntry { key: "box", label: "Box", keywords: &["package", "artifact", "container", "product"] },
    DeckPinIconEntry { key: "boxes", label: "Boxes", keywords: &["inventory", "warehouse", "services", "microservices"] },
    DeckPinIconEntry { key: "package", label: "Package", keywords: &["release", "npm", "crate", "shipping", "delivery"] },
    DeckPinIconEntry { key: "puzzle", label: "Puzzle", keywords: &["plugin", "extension", "addon"] },
    DeckPinIconEntry { key: "app-window", label: "App window", keywords: &["web", "frontend", "ui", "browser"] },
    DeckPinIconEntry { key: "monitor", label: "Monitor", keywords: &["screen", "desktop", "display", "status"] },
    DeckPinIconEntry { key: "laptop", label: "Laptop", keywords: &["device", "workstation", "client"] },
    DeckPinIconEntry { key: "smartphone", label: "Smartphone", keywords: &["mobile", "ios", "android", "app"] },
    DeckPinIconEntry { key: "keyboard", label: "Keyboard", keywords: &["input", "typing", "shortcuts"] },
    // Alerts, security & status
    DeckPinIconEntry { key: "shield", label: "Shield", keywords: &["security", "auth", "defense", "compliance"] },
    DeckPinIconEntry { key: "shield-check", label: "Shield check", keywords: &["verified", "trust", "safe", "audit", "security"] },
    DeckPinIconEntry { key: "lock", label: "Lock", keywords: &["secret", "vault", "private", "security"] },
    DeckPinIconEntry { key: "key", label: "Key", keywords: &["token", "api-key", "auth", "credential"] },
    DeckPinIconEntry { key: "key-round", label: "Key round", keywords: &["access", "login", "sso", "auth"] },
    DeckPinIconEntry { key: "fingerprint", label: "Fingerprint", keywords: &["identity", "biometric", "auth", "security"] },
    DeckPinIconEntry { key: "siren", label: "Siren", keywords: &["incident", "pager", "oncall", "emergency", "alert"] },
    DeckPinIconEntry { key: "bell", label: "Bell", keywords: &["notification", "alert", "reminder", "watch"] },
    DeckPinIconEntry { key: "alert-triangle", label: "Warning", keywords: &["alert", "caution", "risk", "error"] },
    DeckPinIconEntry { key: "circle-alert", label: "Alert", keywords: &["error", "issue", "status", "warning"] },
    DeckPinIconEntry { key: "circle-check", label: "Check", keywords: &["healthy", "ok", "done", "green", "pass"] },
    DeckPinIconEntry { key: "eye", label: "Eye", keywords: &["watch", "observability", "monitor", "inspect"] },
    DeckPinIconEntry { key: "crosshair", label: "Crosshair", keywords: &["precision", "focus", "track", "slo"] },
    DeckPinIconEntry { key: "life-buoy", label: "Life buoy", keywords: &["support", "helpdesk", "tickets", "oncall"] },
    // AI, science & ideas
    DeckPinIconEntry { key: "bot", label: "Bot", keywords: &["agent", "ai", "automation", "llm"] },
    DeckPinIconEntry { key: "brain", label: "Brain", keywords: &["ai", "ml", "model", "intelligence", "memory"] },
    DeckPinIconEntry { key: "sparkles", label: "Sparkles", keywords: &["ai", "magic", "featured", "example", "new"] },
    DeckPinIconEntry { key: "zap", label: "Zap", keywords: &["fast", "energy", "power", "live", "trigger", "realtime"] },
    DeckPinIconEntry { key: "flame", label: "Flame", keywords: &["hot", "fire", "burn", "streak", "incident", "trending"] },
    DeckPinIconEntry { key: "rocket", label: "Rocket", keywords: &["launch", "release", "deploy", "startup", "growth"] },
    DeckPinIconEntry { key: "flask-conical", label: "Flask", keywords: &["experiment", "lab", "ab-test", "research"] },
    DeckPinIconEntry { key: "microscope", label: "Microscope", keywords: &["research", "analysis", "deep-dive", "science"] },
    DeckPinIconEntry { key: "atom", label: "Atom", keywords: &["science", "physics", "core", "react"] },
    DeckPinIconEntry { key: "lightbulb", label: "Lightbulb", keywords: &["idea", "insight", "discovery", "product"] },
    // Finance & business
    DeckPinIconEntry { key: "dollar-sign", label: "Dollar", keywords: &["money", "revenue", "sales", "billing", "cost"] },
    DeckPinIconEntry { key: "circle-dollar-sign", label: "Revenue", keywords: &["mrr", "arr", "finance", "income", "budget"] },
    DeckPinIconEntry { key: "banknote", label: "Banknote", keywords: &["cash", "payroll", "payout", "money"] },
    DeckPinIconEntry { key: "coins", label: "Coins", keywords: &["tokens", "credits", "billing", "usage"] },
    DeckPinIconEntry { key: "bitcoin", label: "Bitcoin", keywords: &["crypto", "btc", "web3", "market"] },
    DeckPinIconEntry { key: "wallet", label: "Wallet", keywords: &["balance", "account", "spend", "treasury"] },
    DeckPinIconEntry { key: "credit-card", label: "Credit card", keywords: &["stripe", "payments", "checkout", "billing"] },
    DeckPinIconEntry { key: "piggy-bank", label: "Savings", keywords: &["budget", "reserve", "savings", "finance"] },
    DeckPinIconEntry { key: "receipt", label: "Receipt", keywords: &["invoice", "expense", "order", "tax"] },
    DeckPinIconEntry { key: "landmark", label: "Bank", keywords: &["treasury", "finance", "institution", "legal"] },
    DeckPinIconEntry { key: "scale", label: "Scale", keywords: &["balance", "legal", "compliance", "compare"] },
    DeckPinIconEntry { key: "briefcase", label: "Briefcase", keywords: &["work", "business", "crm", "deals", "sales"] },
    DeckPinIconEntry { key: "building-2", label: "Company", keywords: &["enterprise", "org", "office", "real-estate"] },
    DeckPinIconEntry { key: "store", label: "Store", keywords: &["shop", "retail", "ecommerce", "pos"] },
    DeckPinIconEntry { key: "shopping-cart", label: "Cart", keywords: &["ecommerce", "orders", "checkout", "conversion"] },
    DeckPinIconEntry { key: "shopping-bag", label: "Shopping bag", keywords: &["retail", "orders", "merch", "sales"] },
    DeckPinIconEntry { key: "factory", label: "Factory", keywords: &["manufacturing", "supply", "production", "ops"] },
    DeckPinIconEntry { key: "truck", label: "Truck", keywords: &["logistics", "shipping", "delivery", "fleet"] },
    // Tasks, projects & docs
    DeckPinIconEntry { key: "folder", label: "Folder", keywords: &["project", "files", "directory"] },
    DeckPinIconEntry { key: "folder-kanban", label: "Kanban", keywords: &["project", "board", "sprint", "roadmap"] },
    DeckPinIconEntry { key: "list-todo", label: "Todo", keywords: &["tasks", "backlog", "queue", "checklist"] },
    DeckPinIconEntry { key: "list-checks", label: "Checklist", keywords: &["qa", "launch", "audit", "tasks"] },
    DeckPinIconEntry { key: "check-square", label: "Checked", keywords: &["done", "completed", "tasks"] },
    DeckPinIconEntry { key: "clipboard-list", label: "Clipboard", keywords: &["spec", "report", "inventory", "log"] },
    DeckPinIconEntry { key: "milestone", label: "Milestone", keywords: &["roadmap", "release", "quarter", "okrs"] },
    DeckPinIconEntry { key: "file-text", label: "Document", keywords: &["notes", "report", "digest", "summary"] },
    DeckPinIconEntry { key: "notebook", label: "Notebook", keywords: &["journal", "notes", "research", "log"] },
    DeckPinIconEntry { key: "book", label: "Book", keywords: &["docs", "wiki", "manual", "reading"] },
    DeckPinIconEntry { key: "book-open", label: "Open book", keywords: &["knowledge", "guide", "handbook", "study"] },
    DeckPinIconEntry { key: "library", label: "Library", keywords: &["catalog", "archive", "collection"] },
    DeckPinIconEntry { key: "newspaper", label: "News", keywords: &["feed", "press", "digest", "briefing"] },
    DeckPinIconEntry { key: "rss", label: "RSS feed", keywords: &["blog", "syndication", "news", "updates"] },
    DeckPinIconEntry { key: "bookmark", label: "Bookmark", keywords: &["saved", "reading", "reference"] },
    DeckPinIconEntry { key: "archive", label: "Archive", keywords: &["history", "cold", "vault", "old"] },
    DeckPinIconEntry { key: "tag", label: "Tag", keywords: &["label", "category", "pricing", "release"] },
    DeckPinIconEntry { key: "hash", label: "Hash", keywords: &["channel", "slack", "topic", "count"] },
    DeckPinIconEntry { key: "ticket", label: "Ticket", keywords: &["support", "jira", "linear", "zendesk", "issue"] },
    DeckPinIconEntry { key: "filter", label: "Filter", keywords: &["funnel", "pipeline", "conversion", "query"] },
    DeckPinIconEntry { key: "search", label: "Search", keywords: &["find", "query", "seo", "discovery"] },
    DeckPinIconEntry { key: "link-2", label: "Link", keywords: &["url", "backlinks", "references", "web"] },
    DeckPinIconEntry { key: "pin", label: "Pin", keywords: &["pinned", "favorite", "sticky"] },
    // Communication & people
    DeckPinIconEntry { key: "inbox", label: "Inbox", keywords: &["triage", "queue", "messages", "email"] },
    DeckPinIconEntry { key: "mail", label: "Mail", keywords: &["email", "newsletter", "outreach", "campaigns"] },
    DeckPinIconEntry { key: "message-square", label: "Messages", keywords: &["chat", "slack", "support", "feedback"] },
    DeckPinIconEntry { key: "megaphone", label: "Megaphone", keywords: &["marketing", "announcements", "social", "growth"] },
    DeckPinIconEntry { key: "send", label: "Send", keywords: &["outreach", "dispatch", "delivery", "telegram"] },
    DeckPinIconEntry { key: "phone", label: "Phone", keywords: &["calls", "sales", "support", "voice"] },
    DeckPinIconEntry { key: "users", label: "Team", keywords: &["people", "customers", "hr", "cohort", "users"] },
    DeckPinIconEntry { key: "graduation-cap", label: "Education", keywords: &["learning", "courses", "training", "onboarding"] },
    // Time & calendar
    DeckPinIconEntry { key: "calendar", label: "Calendar", keywords: &["schedule", "events", "meetings", "agenda"] },
    DeckPinIconEntry { key: "calendar-clock", label: "Schedule", keywords: &["cron", "deadlines", "upcoming", "agenda"] },
    DeckPinIconEntry { key: "clock", label: "Clock", keywords: &["time", "timezone", "uptime", "hours"] },
    DeckPinIconEntry { key: "timer", label: "Timer", keywords: &["latency", "sla", "stopwatch", "sprint"] },
    DeckPinIconEntry { key: "alarm-clock", label: "Alarm", keywords: &["reminder", "deadline", "wake"] },
    DeckPinIconEntry { key: "hourglass", label: "Hourglass", keywords: &["wait", "runway", "countdown", "duration"] },
    DeckPinIconEntry { key: "watch", label: "Watch", keywords: &["wearable", "health", "fitness", "time"] },
    DeckPinIconEntry { key: "refresh-cw", label: "Refresh", keywords: &["sync", "loop", "cron", "recurring"] },
    // World, travel & environment
    DeckPinIconEntry { key: "globe", label: "Globe", keywords: &["world", "web", "traffic", "cdn", "regions", "i18n"] },
    DeckPinIconEntry { key: "map", label: "Map", keywords: &["geo", "regions", "travel", "territory"] },
    DeckPinIconEntry { key: "map-pin", label: "Location", keywords: &["place", "office", "store", "gps"] },
    DeckPinIconEntry { key: "compass", label: "Compass", keywords: &["explore", "strategy", "direction", "north-star"] },
    DeckPinIconEntry { key: "navigation", label: "Navigation", keywords: &["route", "fleet", "gps", "direction"] },
    DeckPinIconEntry { key: "route", label: "Route", keywords: &["journey", "path", "logistics", "network"] },
    DeckPinIconEntry { key: "plane", label: "Plane", keywords: &["flight", "travel", "trips", "aviation"] },
    DeckPinIconEntry { key: "car", label: "Car", keywords: &["auto", "fleet", "commute", "ev"] },
    DeckPinIconEntry { key: "ship", label: "Ship", keywords: &["freight", "maritime", "release", "docker"] },
    DeckPinIconEntry { key: "anchor", label: "Anchor", keywords: &["stable", "core", "port", "base"] },
    DeckPinIconEntry { key: "house", label: "Home", keywords: &["smarthome", "iot", "personal", "overview"] },
    DeckPinIconEntry { key: "sun", label: "Sun", keywords: &["weather", "solar", "day", "morning", "energy"] },
    DeckPinIconEntry { key: "moon", label: "Moon", keywords: &["night", "sleep", "overnight", "dark"] },
    DeckPinIconEntry { key: "cloud-sun", label: "Weather", keywords: &["forecast", "climate", "outdoor"] },
    DeckPinIconEntry { key: "thermometer", label: "Temperature", keywords: &["iot", "sensor", "weather", "heat", "hvac"] },
    DeckPinIconEntry { key: "droplets", label: "Water", keywords: &["humidity", "rain", "hydration", "sensor"] },
    DeckPinIconEntry { key: "wind", label: "Wind", keywords: &["air", "aqi", "weather", "energy"] },
    DeckPinIconEntry { key: "waves", label: "Waves", keywords: &["surf", "ocean", "tide", "flow", "audio"] },
    DeckPinIconEntry { key: "mountain", label: "Mountain", keywords: &["peak", "summit", "outdoor", "hiking"] },
    DeckPinIconEntry { key: "leaf", label: "Leaf", keywords: &["eco", "carbon", "green", "sustainability", "garden"] },
    DeckPinIconEntry { key: "sprout", label: "Sprout", keywords: &["growth", "seed", "garden", "plants", "early"] },
    DeckPinIconEntry { key: "fuel", label: "Fuel", keywords: &["gas", "energy", "ev", "usage", "burn"] },
    DeckPinIconEntry { key: "battery-charging", label: "Battery", keywords: &["power", "energy", "ev", "solar", "ups"] },
    DeckPinIconEntry { key: "umbrella", label: "Umbrella", keywords: &["insurance", "rain", "protection", "coverage"] },
    // Health, lifestyle & media
    DeckPinIconEntry { key: "heart", label: "Heart", keywords: &["favorite", "health", "likes", "love", "nps"] },
    DeckPinIconEntry { key: "heart-pulse", label: "Health pulse", keywords: &["fitness", "vitals", "biometrics", "medical"] },
    DeckPinIconEntry { key: "dumbbell", label: "Fitness", keywords: &["workout", "gym", "training", "health"] },
    DeckPinIconEntry { key: "coffee", label: "Coffee", keywords: &["morning", "daily", "briefing", "standup"] },
    DeckPinIconEntry { key: "utensils", label: "Food", keywords: &["meals", "nutrition", "restaurant", "dining"] },
    DeckPinIconEntry { key: "star", label: "Star", keywords: &["favorite", "rating", "reviews", "github", "top"] },
    DeckPinIconEntry { key: "trophy", label: "Trophy", keywords: &["leaderboard", "wins", "awards", "sports"] },
    DeckPinIconEntry { key: "award", label: "Award", keywords: &["badge", "certification", "quality", "top"] },
    DeckPinIconEntry { key: "crown", label: "Crown", keywords: &["vip", "enterprise", "leader", "exec"] },
    DeckPinIconEntry { key: "gem", label: "Gem", keywords: &["premium", "value", "ruby", "treasure"] },
    DeckPinIconEntry { key: "palette", label: "Palette", keywords: &["design", "brand", "art", "creative"] },
    DeckPinIconEntry { key: "camera", label: "Camera", keywords: &["photos", "media", "cctv", "vision"] },
    DeckPinIconEntry { key: "aperture", label: "Aperture", keywords: &["lens", "photo", "focus", "media"] },
    DeckPinIconEntry { key: "image", label: "Image", keywords: &["gallery", "assets", "media", "visual"] },
    DeckPinIconEntry { key: "video", label: "Video", keywords: &["youtube", "stream", "calls", "media"] },
    DeckPinIconEntry { key: "film", label: "Film", keywords: &["movies", "production", "media", "content"] },
    DeckPinIconEntry { key: "tv", label: "TV", keywords: &["kiosk", "wallboard", "screen", "media"] },
    DeckPinIconEntry { key: "airplay", label: "Airplay", keywords: &["cast", "display", "screen", "stream"] },
    DeckPinIconEntry { key: "play", label: "Play", keywords: &["media", "stream", "active", "run"] },
    DeckPinIconEntry { key: "music", label: "Music", keywords: &["spotify", "audio", "playlist", "sound"] },
    DeckPinIconEntry { key: "headphones", label: "Headphones", keywords: &["audio", "podcast", "support", "music"] },
    DeckPinIconEntry { key: "mic", label: "Microphone", keywords: &["voice", "podcast", "recording", "meeting"] },
    DeckPinIconEntry { key: "podcast", label: "Podcast", keywords: &["broadcast", "audio", "episodes", "feed"] },
    DeckPinIconEntry { key: "gamepad-2", label: "Gaming", keywords: &["games", "steam", "play", "esports"] },
    DeckPinIconEntry { key: "qr-code", label: "QR code", keywords: &["scan", "link", "inventory", "checkin"] },
];

/// Open and seed the pin customization modal for `deck_id`.
pub fn open_for_deck(s: &mut State, deck_id: &str) {
    let existing_pin: Option<DeckPin> = s
        .deck
        .list
        .iter()
        .find(|d| d.id == deck_id)
        .and_then(|d| d.pin.clone());

    s.deck.view.pin_loaded_deck_id = Some(deck_id.to_string());
    s.deck.view.pin_icon = existing_pin
        .as_ref()
        .map(|p| p.icon.clone())
        .filter(|k| !k.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_DECK_PIN_ICON.to_string());
    s.deck.view.pin_color = existing_pin
        .as_ref()
        .and_then(|p| p.color.as_deref())
        .and_then(|c| resolve_color_key(Some(c)))
        .map(|k| k.as_str().to_string());
    s.deck.view.pin_label = TextEdit::new(
        existing_pin
            .as_ref()
            .and_then(|p| p.label.clone())
            .unwrap_or_default(),
    );
    s.deck.view.pin_search = TextEdit::new("");
    s.deck.view.pin_error = None;
    s.deck.view.pin_busy = false;

    if let Some(entry) = s.deck.open.get_mut(deck_id) {
        entry.pin_dialog_open = true;
    }
    s.deck.view.list_pin_dialog_deck_id = Some(deck_id.to_string());
    s.ui.open(&format!("deck/pin-dialog/{deck_id}"));
}

/// Close any open pin dialog for `deck_id`.
pub fn close_for_deck(s: &mut State, deck_id: &str) {
    if let Some(entry) = s.deck.open.get_mut(deck_id) {
        entry.pin_dialog_open = false;
    }
    if s.deck.view.list_pin_dialog_deck_id.as_deref() == Some(deck_id) {
        s.deck.view.list_pin_dialog_deck_id = None;
    }
    s.deck.view.pin_error = None;
    s.ui.close(&format!("deck/pin-dialog/{deck_id}"));
}

fn find_deck_info<'a>(s: &'a State, deck_id: &str) -> (String, Option<&'a DeckPin>) {
    let summary = s.deck.list.iter().find(|d| d.id == deck_id);
    let title = summary
        .map(|d| d.title.as_str())
        .or_else(|| {
            s.deck
                .open
                .get(deck_id)
                .and_then(|e| e.detail.as_ref())
                .map(|d| d.doc.title.as_str())
        })
        .unwrap_or("Untitled Deck");
    let title_clean = if title.trim().is_empty() {
        "Untitled Deck".to_string()
    } else {
        title.to_string()
    };
    (title_clean, summary.and_then(|d| d.pin.as_ref()))
}

fn filter_icons(query: &str) -> Vec<&'static DeckPinIconEntry> {
    let tokens: Vec<String> = query
        .trim()
        .to_lowercase()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    if tokens.is_empty() {
        return DECK_PIN_ICONS.iter().collect();
    }
    DECK_PIN_ICONS
        .iter()
        .filter(|entry| {
            let mut hay = String::with_capacity(entry.key.len() + entry.label.len() + 64);
            hay.push_str(&entry.key.to_lowercase());
            hay.push(' ');
            hay.push_str(&entry.label.to_lowercase());
            for kw in entry.keywords {
                hay.push(' ');
                hay.push_str(&kw.to_lowercase());
            }
            tokens.iter().all(|tok| hay.contains(tok.as_str()))
        })
        .collect()
}

fn apply_pin_summary(s: &mut State, updated: DeckSummary) {
    if let Some(existing) = s.deck.list.iter_mut().find(|d| d.id == updated.id) {
        *existing = updated;
    } else {
        s.deck.list.push(updated);
    }
}

/// Frozen seam: renders the pin customization modal for `deck_id` when open.
pub fn view(s: &State, cx: &mut Cx<State>, deck_id: &str) -> Option<El> {
    let entry_open = s
        .deck
        .open
        .get(deck_id)
        .is_some_and(|e| e.pin_dialog_open);
    let list_open = s.deck.view.list_pin_dialog_deck_id.as_deref() == Some(deck_id);
    if !entry_open && !list_open {
        return None;
    }

    let t = tok(cx);
    let (deck_title, existing_pin) = find_deck_info(s, deck_id);
    let is_editing = existing_pin.is_some();
    let existing_order = existing_pin.map(|p| p.order);
    let busy = s.deck.view.pin_busy;

    let active_icon = if s.deck.view.pin_loaded_deck_id.as_deref() == Some(deck_id)
        && !s.deck.view.pin_icon.is_empty()
    {
        s.deck.view.pin_icon.as_str()
    } else {
        existing_pin
            .map(|p| p.icon.as_str())
            .filter(|k| !k.is_empty())
            .unwrap_or(DEFAULT_DECK_PIN_ICON)
    };

    let active_color_key: Option<ProjectColorKey> =
        if s.deck.view.pin_loaded_deck_id.as_deref() == Some(deck_id) {
            resolve_color_key(s.deck.view.pin_color.as_deref())
        } else {
            resolve_color_key(existing_pin.and_then(|p| p.color.as_deref()))
        };

    let preview_icon_color: Color = active_color_key
        .map(|k| k.token_color(t))
        .unwrap_or(t.fg_secondary);

    let custom_label = s.deck.view.pin_label.text.trim();
    let preview_label = if custom_label.is_empty() {
        deck_title.clone()
    } else {
        custom_label.to_string()
    };

    let dialog_key = format!("deck/pin-dialog/{deck_id}");
    let title_key = format!("{dialog_key}/title");
    let desc_key = format!("{dialog_key}/desc");

    let mut body = col().w_full().gap(14.0);

    // Header
    body = body.child(dialog_header(vec![
        dialog_title(
            cx,
            Some(&title_key),
            if is_editing {
                "Customize pinned Deck"
            } else {
                "Pin Deck to sidebar"
            },
        ),
        dialog_description(
            cx,
            Some(&desc_key),
            "Choose an icon, accent colour, and optional short label for the left navigation rail.",
        ),
    ]));

    // Live sidebar row preview
    body = body.child(
        col()
            .w_full()
            .gap(6.0)
            .child(
                text("Preview")
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_secondary),
            )
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .py(10.0)
                    .px(12.0)
                    .radius(radius::MD)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_subtle)
                    .child(
                        row()
                            .w(210.0)
                            .h(30.0)
                            .items_center()
                            .gap(8.0)
                            .px(10.0)
                            .radius(radius::SM)
                            .fill(t.bg_layer_2)
                            .border(1.0, t.border_subtle)
                            .child(icons::deck_pin_icon(active_icon, 15.0, preview_icon_color))
                            .child(
                                text(preview_label)
                                    .font(text_sm(weight::MEDIUM))
                                    .color(t.fg_primary)
                                    .truncate()
                                    .grow(1.0)
                                    .min_w(0.0),
                            ),
                    ),
            ),
    );

    // Optional label override input
    let label_input = input_with(
        cx,
        format!("{dialog_key}/label-input"),
        &s.deck.view.pin_label,
        InputProps::default()
            .placeholder(deck_title.clone())
            .max_len(80)
            .disabled(busy)
            .a11y_label("Sidebar label"),
    )
    .h(32.0)
    .on_edit(|st: &mut State| &mut st.deck.view.pin_label);

    body = body.child(
        col()
            .w_full()
            .gap(5.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        text("Sidebar label")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_primary),
                    )
                    .child(
                        text("Optional")
                            .font(text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            )
            .child(label_input),
    );

    // Accent colour swatch radiogroup
    let mut swatches = row().w_full().items_center().flex_wrap().gap(8.0);

    // Default (neutral) swatch
    let default_selected = active_color_key.is_none();
    let default_swatch = row()
        .key(format!("{dialog_key}/color/default"))
        .w(24.0)
        .h(24.0)
        .items_center()
        .justify_center()
        .radius(radius::FULL)
        .fill(t.bg_layer_2)
        .border(
            if default_selected { 2.0 } else { 1.0 },
            if default_selected {
                t.foreground
            } else {
                t.border_strong
            },
        )
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .child(icons::slash(12.0, t.fg_tertiary))
        .on_press(|st: &mut State, _tx: &mut Tx| {
            st.deck.view.pin_color = None;
        });
    swatches = swatches.child(tooltip(default_swatch, "Default"));

    for ckey in PROJECT_COLOR_KEYS {
        let swatch_color = ckey.token_color(t);
        let selected = active_color_key == Some(ckey);
        let ckey_str = ckey.as_str();
        let ckey_owned = ckey_str.to_string();
        let dot = row()
            .key(format!("{dialog_key}/color/{ckey_str}"))
            .w(24.0)
            .h(24.0)
            .items_center()
            .justify_center()
            .radius(radius::FULL)
            .fill(swatch_color)
            .border(
                if selected { 2.0 } else { 1.0 },
                if selected {
                    t.foreground
                } else {
                    swatch_color.alpha(0.6)
                },
            )
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .child(if selected {
                icons::check(12.0, t.background)
            } else {
                el().w(12.0).h(12.0)
            })
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                st.deck.view.pin_color = Some(ckey_owned.clone());
            });
        swatches = swatches.child(tooltip(dot, ckey.label()));
    }

    body = body.child(
        col()
            .w_full()
            .gap(6.0)
            .child(
                text("Accent colour")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_primary),
            )
            .child(swatches),
    );

    // Icon picker with search
    let filtered_icons = filter_icons(&s.deck.view.pin_search.text);
    let search_input = input_with(
        cx,
        format!("{dialog_key}/icon-search"),
        &s.deck.view.pin_search,
        InputProps::default()
            .placeholder("Search icons…")
            .disabled(busy)
            .a11y_label("Search icons"),
    )
    .h(30.0)
    .on_edit(|st: &mut State| &mut st.deck.view.pin_search);

    let icon_grid_area = if filtered_icons.is_empty() {
        row()
            .w_full()
            .h(120.0)
            .items_center()
            .justify_center()
            .radius(radius::MD)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(
                text(format!(
                    "No icons match \"{}\"",
                    s.deck.view.pin_search.text.trim()
                ))
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary),
            )
    } else {
        let tracks = [GridTrack::fr(1.0); 8];
        let mut grid = col()
            .key(format!("{dialog_key}/icon-grid"))
            .w_full()
            .grid_columns(&tracks)
            .gap(4.0)
            .padding(6.0);
        for entry in filtered_icons {
            let selected = active_icon == entry.key;
            let ekey = entry.key.to_string();
            let icon_color = if selected {
                active_color_key
                    .map(|k| k.token_color(t))
                    .unwrap_or(t.fg_accent)
            } else {
                t.fg_secondary
            };
            let cell = row()
                .key(format!("{dialog_key}/icon/{}", entry.key))
                .h(34.0)
                .items_center()
                .justify_center()
                .radius(radius::SM)
                .fill(if selected {
                    t.fg_accent.alpha(0.14)
                } else {
                    Color::TRANSPARENT
                })
                .border(
                    1.0,
                    if selected {
                        t.fg_accent.alpha(0.55)
                    } else {
                        Color::TRANSPARENT
                    },
                )
                .hover_fill(if selected {
                    t.fg_accent.alpha(0.20)
                } else {
                    t.bg_layer_2
                })
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .child(icons::deck_pin_icon(entry.key, 16.0, icon_color))
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    st.deck.view.pin_icon = ekey.clone();
                });
            grid = grid.child(tooltip(cell, entry.label));
        }

        col()
            .w_full()
            .h(184.0)
            .min_h(0.0)
            .radius(radius::MD)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .scroll(ScrollSpec::default())
            .child(grid)
    };

    body = body.child(
        col()
            .w_full()
            .gap(6.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        text("Icon")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_primary),
                    )
                    .child(
                        text(format!("{} icons", DECK_PIN_ICONS.len()))
                            .font(text_px(10.5, 13.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            )
            .child(search_input)
            .child(icon_grid_area),
    );

    if let Some(ref err) = s.deck.view.pin_error {
        body = body.child(
            row()
                .w_full()
                .items_center()
                .gap(6.0)
                .px(10.0)
                .py(7.0)
                .radius(radius::SM)
                .fill(t.status_danger_fg.alpha(0.10))
                .border(1.0, t.status_danger_fg.alpha(0.30))
                .child(icons::alert_circle(13.0, t.status_danger_fg))
                .child(
                    text(err.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .wrap(),
                ),
        );
    }

    // Footer actions
    let mut footer_items: Vec<El> = Vec::new();
    if is_editing {
        let did_unpin = deck_id.to_string();
        footer_items.push(
            button_with(
                cx,
                ButtonContent::from("Unpin"),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                    .key(format!("{dialog_key}/unpin"))
                    .disabled(busy),
            )
            .color(t.status_danger_fg)
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                st.deck.view.pin_busy = true;
                st.deck.view.pin_error = None;
                let did_cb = did_unpin.clone();
                st.rpc.call::<methods::DeckPinSet>(
                    (did_unpin.clone(), false, None, None, None, None),
                    move |st2, res, _tx2| {
                        st2.deck.view.pin_busy = false;
                        match res {
                            Ok(summary) => {
                                apply_pin_summary(st2, summary);
                                close_for_deck(st2, &did_cb);
                            }
                            Err(err) => {
                                st2.deck.view.pin_error = Some(err.to_string());
                            }
                        }
                    },
                );
            }),
        );
        footer_items.push(spacer());
    }

    let did_cancel = deck_id.to_string();
    footer_items.push(
        button_with(
            cx,
            ButtonContent::from("Cancel"),
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                .key(format!("{dialog_key}/cancel"))
                .disabled(busy),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            close_for_deck(st, &did_cancel);
        }),
    );

    let did_save = deck_id.to_string();
    let save_label = if busy {
        "Saving…"
    } else if is_editing {
        "Save"
    } else {
        "Pin to sidebar"
    };
    footer_items.push(
        button_with(
            cx,
            ButtonContent::from(save_label),
            ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                .key(format!("{dialog_key}/save"))
                .disabled(busy),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            st.deck.view.pin_busy = true;
            st.deck.view.pin_error = None;
            let icon = if st.deck.view.pin_icon.trim().is_empty() {
                DEFAULT_DECK_PIN_ICON.to_string()
            } else {
                st.deck.view.pin_icon.trim().to_string()
            };
            let color = st.deck.view.pin_color.clone();
            let trimmed_label = st.deck.view.pin_label.text.trim().to_string();
            let label = if trimmed_label.is_empty() {
                None
            } else {
                Some(trimmed_label)
            };
            let did_cb = did_save.clone();
            st.rpc.call::<methods::DeckPinSet>(
                (did_save.clone(), true, Some(icon), color, label, existing_order),
                move |st2, res, _tx2| {
                    st2.deck.view.pin_busy = false;
                    match res {
                        Ok(summary) => {
                            apply_pin_summary(st2, summary);
                            close_for_deck(st2, &did_cb);
                        }
                        Err(err) => {
                            st2.deck.view.pin_error = Some(err.to_string());
                        }
                    }
                },
            );
        }),
    );

    body = body.child(dialog_footer(cx, footer_items, DialogFooterProps::default()));

    let did_close = deck_id.to_string();
    Some(dialog_with(
        cx,
        dialog_key,
        true,
        body,
        DialogProps::default()
            .max_width(480.0)
            .padding(20.0)
            .title_key(title_key)
            .description_key(desc_key)
            .on_close(move |st, _tx| {
                close_for_deck(st, &did_close);
            }),
    ))
}
