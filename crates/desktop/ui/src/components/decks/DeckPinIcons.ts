import {
  Activity,
  Airplay,
  AlarmClock,
  AlertTriangle,
  Anchor,
  Aperture,
  AppWindow,
  Archive,
  Atom,
  Award,
  Banknote,
  BatteryCharging,
  Bell,
  Binary,
  Bitcoin,
  Blocks,
  Book,
  BookOpen,
  Bookmark,
  Bot,
  Box,
  Boxes,
  Brain,
  Briefcase,
  Bug,
  Building2,
  Calendar,
  CalendarClock,
  Camera,
  Car,
  ChartArea,
  ChartBar,
  ChartCandlestick,
  ChartColumn,
  ChartLine,
  ChartPie,
  CheckSquare,
  CircleAlert,
  CircleCheck,
  CircleDollarSign,
  ClipboardList,
  Clock,
  Cloud,
  CloudLightning,
  CloudSun,
  Code,
  Code2,
  Coffee,
  Coins,
  Compass,
  Container,
  Cpu,
  CreditCard,
  Crosshair,
  Crown,
  Database,
  DollarSign,
  Droplets,
  Dumbbell,
  Eye,
  Factory,
  FileCode2,
  FileSpreadsheet,
  FileText,
  Film,
  Filter,
  Fingerprint,
  Flame,
  FlaskConical,
  Folder,
  FolderKanban,
  Fuel,
  Gamepad2,
  Gauge,
  Gem,
  GitBranch,
  GitCommitHorizontal,
  GitPullRequest,
  Globe,
  GraduationCap,
  Grid2x2,
  Hammer,
  HardDrive,
  Hash,
  Headphones,
  Heart,
  HeartPulse,
  Hourglass,
  House,
  Image,
  Inbox,
  Key,
  KeyRound,
  Keyboard,
  Landmark,
  Laptop,
  Layers,
  LayoutDashboard,
  Leaf,
  Library,
  LifeBuoy,
  Lightbulb,
  Link2,
  ListChecks,
  ListTodo,
  Lock,
  type LucideIcon,
  Mail,
  Map as MapIcon,
  MapPin,
  Megaphone,
  MemoryStick,
  MessageSquare,
  Mic,
  Microscope,
  Milestone,
  Monitor,
  Moon,
  Mountain,
  Music,
  Navigation,
  Network,
  Newspaper,
  Notebook,
  Package,
  Palette,
  Percent,
  Phone,
  PiggyBank,
  Pin,
  Plane,
  Play,
  Plug,
  Podcast,
  Presentation,
  Puzzle,
  QrCode,
  Radar,
  Radio,
  Receipt,
  RefreshCw,
  Rocket,
  Route,
  Rss,
  Scale,
  Search,
  Send,
  Server,
  Settings,
  Shield,
  ShieldCheck,
  Ship,
  ShoppingBag,
  ShoppingCart,
  Signal,
  Siren,
  SlidersHorizontal,
  Smartphone,
  Sparkles,
  Sprout,
  Star,
  Store,
  Sun,
  Table,
  Tag,
  Target,
  Terminal,
  Thermometer,
  Ticket,
  Timer,
  TrendingDown,
  TrendingUp,
  Trophy,
  Truck,
  Tv,
  Umbrella,
  Users,
  Utensils,
  Video,
  Wallet,
  Watch,
  Waves,
  Webhook,
  Wifi,
  Wind,
  Workflow,
  Wrench,
  Zap,
} from 'lucide-react'
import { COLORS, LEGACY_COLORS } from '@/lib/project-style'
import type { DeckSummary } from './types'

export const DEFAULT_DECK_PIN_ICON = 'layout-dashboard'

export type DeckPinIconEntry = {
  key: string
  label: string
  icon: LucideIcon
  keywords: readonly string[]
}

/** Curated ~170 Lucide icons for sidebar-pinned Decks, searchable by name and keywords. */
export const DECK_PIN_ICONS: readonly DeckPinIconEntry[] = [
  // Dashboards, charts & metrics
  { key: 'layout-dashboard', label: 'Dashboard', icon: LayoutDashboard, keywords: ['deck', 'grid', 'panel', 'overview', 'home'] },
  { key: 'activity', label: 'Activity', icon: Activity, keywords: ['pulse', 'health', 'telemetry', 'live', 'monitor', 'heartbeat'] },
  { key: 'gauge', label: 'Gauge', icon: Gauge, keywords: ['speed', 'meter', 'performance', 'kpi', 'score', 'latency'] },
  { key: 'chart-line', label: 'Line chart', icon: ChartLine, keywords: ['trend', 'analytics', 'graph', 'metrics', 'timeseries'] },
  { key: 'chart-bar', label: 'Bar chart', icon: ChartBar, keywords: ['stats', 'analytics', 'histogram', 'metrics'] },
  { key: 'chart-column', label: 'Column chart', icon: ChartColumn, keywords: ['costs', 'spend', 'analytics', 'metrics'] },
  { key: 'chart-area', label: 'Area chart', icon: ChartArea, keywords: ['trend', 'volume', 'analytics', 'graph'] },
  { key: 'chart-pie', label: 'Pie chart', icon: ChartPie, keywords: ['share', 'breakdown', 'ratio', 'analytics'] },
  { key: 'chart-candlestick', label: 'Candlestick', icon: ChartCandlestick, keywords: ['trading', 'stocks', 'finance', 'market', 'crypto'] },
  { key: 'trending-up', label: 'Trending up', icon: TrendingUp, keywords: ['growth', 'profit', 'revenue', 'increase', 'bull'] },
  { key: 'trending-down', label: 'Trending down', icon: TrendingDown, keywords: ['drop', 'decline', 'loss', 'bear'] },
  { key: 'table', label: 'Table', icon: Table, keywords: ['grid', 'spreadsheet', 'rows', 'data'] },
  { key: 'file-spreadsheet', label: 'Spreadsheet', icon: FileSpreadsheet, keywords: ['csv', 'excel', 'sheet', 'report', 'finance'] },
  { key: 'grid-2x2', label: 'Grid', icon: Grid2x2, keywords: ['matrix', 'layout', 'tiles', 'overview'] },
  { key: 'layers', label: 'Layers', icon: Layers, keywords: ['deck', 'stack', 'levels'] },
  { key: 'presentation', label: 'Presentation', icon: Presentation, keywords: ['slides', 'board', 'report', 'exec'] },
  { key: 'percent', label: 'Percent', icon: Percent, keywords: ['rate', 'margin', 'ratio', 'discount'] },
  { key: 'target', label: 'Target', icon: Target, keywords: ['goal', 'okr', 'kpi', 'aim', 'focus'] },

  // Engineering, infra & ops
  { key: 'server', label: 'Server', icon: Server, keywords: ['host', 'backend', 'infra', 'node', 'datacenter', 'ops'] },
  { key: 'database', label: 'Database', icon: Database, keywords: ['sql', 'postgres', 'storage', 'warehouse', 'data'] },
  { key: 'cpu', label: 'CPU', icon: Cpu, keywords: ['compute', 'processor', 'hardware', 'gpu', 'ml'] },
  { key: 'hard-drive', label: 'Hard drive', icon: HardDrive, keywords: ['disk', 'storage', 'volume', 'backup'] },
  { key: 'memory-stick', label: 'Memory', icon: MemoryStick, keywords: ['ram', 'cache', 'hardware'] },
  { key: 'cloud', label: 'Cloud', icon: Cloud, keywords: ['aws', 'gcp', 'azure', 'infra', 'deploy'] },
  { key: 'cloud-lightning', label: 'Cloud outage', icon: CloudLightning, keywords: ['incident', 'storm', 'alert', 'cloud'] },
  { key: 'container', label: 'Container', icon: Container, keywords: ['docker', 'k8s', 'kubernetes', 'pod', 'deploy'] },
  { key: 'network', label: 'Network', icon: Network, keywords: ['mesh', 'cluster', 'topology', 'nodes'] },
  { key: 'wifi', label: 'Wi-Fi', icon: Wifi, keywords: ['wireless', 'internet', 'connection', 'signal'] },
  { key: 'signal', label: 'Signal', icon: Signal, keywords: ['uptime', 'status', 'bars', 'network'] },
  { key: 'radio', label: 'Radio', icon: Radio, keywords: ['stream', 'broadcast', 'live', 'telemetry', 'feed'] },
  { key: 'radar', label: 'Radar', icon: Radar, keywords: ['scan', 'watch', 'monitor', 'release', 'detect'] },
  { key: 'webhook', label: 'Webhook', icon: Webhook, keywords: ['api', 'event', 'trigger', 'integration'] },
  { key: 'workflow', label: 'Workflow', icon: Workflow, keywords: ['pipeline', 'ci', 'automation', 'dag', 'etl'] },
  { key: 'plug', label: 'Plug', icon: Plug, keywords: ['mcp', 'connector', 'integration', 'api', 'plugin'] },
  { key: 'terminal', label: 'Terminal', icon: Terminal, keywords: ['cli', 'shell', 'bash', 'console', 'ssh'] },
  { key: 'code', label: 'Code', icon: Code, keywords: ['dev', 'engineering', 'software', 'programming'] },
  { key: 'code-2', label: 'Code tags', icon: Code2, keywords: ['script', 'dev', 'source', 'html'] },
  { key: 'file-code-2', label: 'Source file', icon: FileCode2, keywords: ['code', 'script', 'repo'] },
  { key: 'binary', label: 'Binary', icon: Binary, keywords: ['data', 'bits', 'low-level', 'system'] },
  { key: 'git-branch', label: 'Git branch', icon: GitBranch, keywords: ['vcs', 'github', 'repo', 'deploy'] },
  { key: 'git-pull-request', label: 'Pull request', icon: GitPullRequest, keywords: ['pr', 'review', 'github', 'merge'] },
  { key: 'git-commit-horizontal', label: 'Git commit', icon: GitCommitHorizontal, keywords: ['changelog', 'release', 'history'] },
  { key: 'bug', label: 'Bug', icon: Bug, keywords: ['issue', 'error', 'debug', 'sentry', 'triage'] },
  { key: 'wrench', label: 'Wrench', icon: Wrench, keywords: ['tools', 'maintenance', 'fix', 'ops'] },
  { key: 'hammer', label: 'Hammer', icon: Hammer, keywords: ['build', 'ci', 'compile', 'forge'] },
  { key: 'settings', label: 'Settings', icon: Settings, keywords: ['config', 'gear', 'system', 'preferences'] },
  { key: 'sliders-horizontal', label: 'Sliders', icon: SlidersHorizontal, keywords: ['controls', 'tuning', 'params', 'config'] },
  { key: 'blocks', label: 'Blocks', icon: Blocks, keywords: ['modules', 'components', 'architecture'] },
  { key: 'box', label: 'Box', icon: Box, keywords: ['package', 'artifact', 'container', 'product'] },
  { key: 'boxes', label: 'Boxes', icon: Boxes, keywords: ['inventory', 'warehouse', 'services', 'microservices'] },
  { key: 'package', label: 'Package', icon: Package, keywords: ['release', 'npm', 'crate', 'shipping', 'delivery'] },
  { key: 'puzzle', label: 'Puzzle', icon: Puzzle, keywords: ['plugin', 'extension', 'addon'] },
  { key: 'app-window', label: 'App window', icon: AppWindow, keywords: ['web', 'frontend', 'ui', 'browser'] },
  { key: 'monitor', label: 'Monitor', icon: Monitor, keywords: ['screen', 'desktop', 'display', 'status'] },
  { key: 'laptop', label: 'Laptop', icon: Laptop, keywords: ['device', 'workstation', 'client'] },
  { key: 'smartphone', label: 'Smartphone', icon: Smartphone, keywords: ['mobile', 'ios', 'android', 'app'] },
  { key: 'keyboard', label: 'Keyboard', icon: Keyboard, keywords: ['input', 'typing', 'shortcuts'] },

  // Alerts, security & status
  { key: 'shield', label: 'Shield', icon: Shield, keywords: ['security', 'auth', 'defense', 'compliance'] },
  { key: 'shield-check', label: 'Shield check', icon: ShieldCheck, keywords: ['verified', 'trust', 'safe', 'audit', 'security'] },
  { key: 'lock', label: 'Lock', icon: Lock, keywords: ['secret', 'vault', 'private', 'security'] },
  { key: 'key', label: 'Key', icon: Key, keywords: ['token', 'api-key', 'auth', 'credential'] },
  { key: 'key-round', label: 'Key round', icon: KeyRound, keywords: ['access', 'login', 'sso', 'auth'] },
  { key: 'fingerprint', label: 'Fingerprint', icon: Fingerprint, keywords: ['identity', 'biometric', 'auth', 'security'] },
  { key: 'siren', label: 'Siren', icon: Siren, keywords: ['incident', 'pager', 'oncall', 'emergency', 'alert'] },
  { key: 'bell', label: 'Bell', icon: Bell, keywords: ['notification', 'alert', 'reminder', 'watch'] },
  { key: 'alert-triangle', label: 'Warning', icon: AlertTriangle, keywords: ['alert', 'caution', 'risk', 'error'] },
  { key: 'circle-alert', label: 'Alert', icon: CircleAlert, keywords: ['error', 'issue', 'status', 'warning'] },
  { key: 'circle-check', label: 'Check', icon: CircleCheck, keywords: ['healthy', 'ok', 'done', 'green', 'pass'] },
  { key: 'eye', label: 'Eye', icon: Eye, keywords: ['watch', 'observability', 'monitor', 'inspect'] },
  { key: 'crosshair', label: 'Crosshair', icon: Crosshair, keywords: ['precision', 'focus', 'track', 'slo'] },
  { key: 'life-buoy', label: 'Life buoy', icon: LifeBuoy, keywords: ['support', 'helpdesk', 'tickets', 'oncall'] },

  // AI, science & ideas
  { key: 'bot', label: 'Bot', icon: Bot, keywords: ['agent', 'ai', 'automation', 'llm'] },
  { key: 'brain', label: 'Brain', icon: Brain, keywords: ['ai', 'ml', 'model', 'intelligence', 'memory'] },
  { key: 'sparkles', label: 'Sparkles', icon: Sparkles, keywords: ['ai', 'magic', 'featured', 'example', 'new'] },
  { key: 'zap', label: 'Zap', icon: Zap, keywords: ['fast', 'energy', 'power', 'live', 'trigger', 'realtime'] },
  { key: 'flame', label: 'Flame', icon: Flame, keywords: ['hot', 'fire', 'burn', 'streak', 'incident', 'trending'] },
  { key: 'rocket', label: 'Rocket', icon: Rocket, keywords: ['launch', 'release', 'deploy', 'startup', 'growth'] },
  { key: 'flask-conical', label: 'Flask', icon: FlaskConical, keywords: ['experiment', 'lab', 'ab-test', 'research'] },
  { key: 'microscope', label: 'Microscope', icon: Microscope, keywords: ['research', 'analysis', 'deep-dive', 'science'] },
  { key: 'atom', label: 'Atom', icon: Atom, keywords: ['science', 'physics', 'core', 'react'] },
  { key: 'lightbulb', label: 'Lightbulb', icon: Lightbulb, keywords: ['idea', 'insight', 'discovery', 'product'] },

  // Finance & business
  { key: 'dollar-sign', label: 'Dollar', icon: DollarSign, keywords: ['money', 'revenue', 'sales', 'billing', 'cost'] },
  { key: 'circle-dollar-sign', label: 'Revenue', icon: CircleDollarSign, keywords: ['mrr', 'arr', 'finance', 'income', 'budget'] },
  { key: 'banknote', label: 'Banknote', icon: Banknote, keywords: ['cash', 'payroll', 'payout', 'money'] },
  { key: 'coins', label: 'Coins', icon: Coins, keywords: ['tokens', 'credits', 'billing', 'usage'] },
  { key: 'bitcoin', label: 'Bitcoin', icon: Bitcoin, keywords: ['crypto', 'btc', 'web3', 'market'] },
  { key: 'wallet', label: 'Wallet', icon: Wallet, keywords: ['balance', 'account', 'spend', 'treasury'] },
  { key: 'credit-card', label: 'Credit card', icon: CreditCard, keywords: ['stripe', 'payments', 'checkout', 'billing'] },
  { key: 'piggy-bank', label: 'Savings', icon: PiggyBank, keywords: ['budget', 'reserve', 'savings', 'finance'] },
  { key: 'receipt', label: 'Receipt', icon: Receipt, keywords: ['invoice', 'expense', 'order', 'tax'] },
  { key: 'landmark', label: 'Bank', icon: Landmark, keywords: ['treasury', 'finance', 'institution', 'legal'] },
  { key: 'scale', label: 'Scale', icon: Scale, keywords: ['balance', 'legal', 'compliance', 'compare'] },
  { key: 'briefcase', label: 'Briefcase', icon: Briefcase, keywords: ['work', 'business', 'crm', 'deals', 'sales'] },
  { key: 'building-2', label: 'Company', icon: Building2, keywords: ['enterprise', 'org', 'office', 'real-estate'] },
  { key: 'store', label: 'Store', icon: Store, keywords: ['shop', 'retail', 'ecommerce', 'pos'] },
  { key: 'shopping-cart', label: 'Cart', icon: ShoppingCart, keywords: ['ecommerce', 'orders', 'checkout', 'conversion'] },
  { key: 'shopping-bag', label: 'Shopping bag', icon: ShoppingBag, keywords: ['retail', 'orders', 'merch', 'sales'] },
  { key: 'factory', label: 'Factory', icon: Factory, keywords: ['manufacturing', 'supply', 'production', 'ops'] },
  { key: 'truck', label: 'Truck', icon: Truck, keywords: ['logistics', 'shipping', 'delivery', 'fleet'] },

  // Tasks, projects & docs
  { key: 'folder', label: 'Folder', icon: Folder, keywords: ['project', 'files', 'directory'] },
  { key: 'folder-kanban', label: 'Kanban', icon: FolderKanban, keywords: ['project', 'board', 'sprint', 'roadmap'] },
  { key: 'list-todo', label: 'Todo', icon: ListTodo, keywords: ['tasks', 'backlog', 'queue', 'checklist'] },
  { key: 'list-checks', label: 'Checklist', icon: ListChecks, keywords: ['qa', 'launch', 'audit', 'tasks'] },
  { key: 'check-square', label: 'Checked', icon: CheckSquare, keywords: ['done', 'completed', 'tasks'] },
  { key: 'clipboard-list', label: 'Clipboard', icon: ClipboardList, keywords: ['spec', 'report', 'inventory', 'log'] },
  { key: 'milestone', label: 'Milestone', icon: Milestone, keywords: ['roadmap', 'release', 'quarter', 'okrs'] },
  { key: 'file-text', label: 'Document', icon: FileText, keywords: ['notes', 'report', 'digest', 'summary'] },
  { key: 'notebook', label: 'Notebook', icon: Notebook, keywords: ['journal', 'notes', 'research', 'log'] },
  { key: 'book', label: 'Book', icon: Book, keywords: ['docs', 'wiki', 'manual', 'reading'] },
  { key: 'book-open', label: 'Open book', icon: BookOpen, keywords: ['knowledge', 'guide', 'handbook', 'study'] },
  { key: 'library', label: 'Library', icon: Library, keywords: ['catalog', 'archive', 'collection'] },
  { key: 'newspaper', label: 'News', icon: Newspaper, keywords: ['feed', 'press', 'digest', 'briefing'] },
  { key: 'rss', label: 'RSS feed', icon: Rss, keywords: ['blog', 'syndication', 'news', 'updates'] },
  { key: 'bookmark', label: 'Bookmark', icon: Bookmark, keywords: ['saved', 'reading', 'reference'] },
  { key: 'archive', label: 'Archive', icon: Archive, keywords: ['history', 'cold', 'vault', 'old'] },
  { key: 'tag', label: 'Tag', icon: Tag, keywords: ['label', 'category', 'pricing', 'release'] },
  { key: 'hash', label: 'Hash', icon: Hash, keywords: ['channel', 'slack', 'topic', 'count'] },
  { key: 'ticket', label: 'Ticket', icon: Ticket, keywords: ['support', 'jira', 'linear', 'zendesk', 'issue'] },
  { key: 'filter', label: 'Filter', icon: Filter, keywords: ['funnel', 'pipeline', 'conversion', 'query'] },
  { key: 'search', label: 'Search', icon: Search, keywords: ['find', 'query', 'seo', 'discovery'] },
  { key: 'link-2', label: 'Link', icon: Link2, keywords: ['url', 'backlinks', 'references', 'web'] },
  { key: 'pin', label: 'Pin', icon: Pin, keywords: ['pinned', 'favorite', 'sticky'] },

  // Communication & people
  { key: 'inbox', label: 'Inbox', icon: Inbox, keywords: ['triage', 'queue', 'messages', 'email'] },
  { key: 'mail', label: 'Mail', icon: Mail, keywords: ['email', 'newsletter', 'outreach', 'campaigns'] },
  { key: 'message-square', label: 'Messages', icon: MessageSquare, keywords: ['chat', 'slack', 'support', 'feedback'] },
  { key: 'megaphone', label: 'Megaphone', icon: Megaphone, keywords: ['marketing', 'announcements', 'social', 'growth'] },
  { key: 'send', label: 'Send', icon: Send, keywords: ['outreach', 'dispatch', 'delivery', 'telegram'] },
  { key: 'phone', label: 'Phone', icon: Phone, keywords: ['calls', 'sales', 'support', 'voice'] },
  { key: 'users', label: 'Team', icon: Users, keywords: ['people', 'customers', 'hr', 'cohort', 'users'] },
  { key: 'graduation-cap', label: 'Education', icon: GraduationCap, keywords: ['learning', 'courses', 'training', 'onboarding'] },

  // Time & calendar
  { key: 'calendar', label: 'Calendar', icon: Calendar, keywords: ['schedule', 'events', 'meetings', 'agenda'] },
  { key: 'calendar-clock', label: 'Schedule', icon: CalendarClock, keywords: ['cron', 'deadlines', 'upcoming', 'agenda'] },
  { key: 'clock', label: 'Clock', icon: Clock, keywords: ['time', 'timezone', 'uptime', 'hours'] },
  { key: 'timer', label: 'Timer', icon: Timer, keywords: ['latency', 'sla', 'stopwatch', 'sprint'] },
  { key: 'alarm-clock', label: 'Alarm', icon: AlarmClock, keywords: ['reminder', 'deadline', 'wake'] },
  { key: 'hourglass', label: 'Hourglass', icon: Hourglass, keywords: ['wait', 'runway', 'countdown', 'duration'] },
  { key: 'watch', label: 'Watch', icon: Watch, keywords: ['wearable', 'health', 'fitness', 'time'] },
  { key: 'refresh-cw', label: 'Refresh', icon: RefreshCw, keywords: ['sync', 'loop', 'cron', 'recurring'] },

  // World, travel & environment
  { key: 'globe', label: 'Globe', icon: Globe, keywords: ['world', 'web', 'traffic', 'cdn', 'regions', 'i18n'] },
  { key: 'map', label: 'Map', icon: MapIcon, keywords: ['geo', 'regions', 'travel', 'territory'] },
  { key: 'map-pin', label: 'Location', icon: MapPin, keywords: ['place', 'office', 'store', 'gps'] },
  { key: 'compass', label: 'Compass', icon: Compass, keywords: ['explore', 'strategy', 'direction', 'north-star'] },
  { key: 'navigation', label: 'Navigation', icon: Navigation, keywords: ['route', 'fleet', 'gps', 'direction'] },
  { key: 'route', label: 'Route', icon: Route, keywords: ['journey', 'path', 'logistics', 'network'] },
  { key: 'plane', label: 'Plane', icon: Plane, keywords: ['flight', 'travel', 'trips', 'aviation'] },
  { key: 'car', label: 'Car', icon: Car, keywords: ['auto', 'fleet', 'commute', 'ev'] },
  { key: 'ship', label: 'Ship', icon: Ship, keywords: ['freight', 'maritime', 'release', 'docker'] },
  { key: 'anchor', label: 'Anchor', icon: Anchor, keywords: ['stable', 'core', 'port', 'base'] },
  { key: 'house', label: 'Home', icon: House, keywords: ['smarthome', 'iot', 'personal', 'overview'] },
  { key: 'sun', label: 'Sun', icon: Sun, keywords: ['weather', 'solar', 'day', 'morning', 'energy'] },
  { key: 'moon', label: 'Moon', icon: Moon, keywords: ['night', 'sleep', 'overnight', 'dark'] },
  { key: 'cloud-sun', label: 'Weather', icon: CloudSun, keywords: ['forecast', 'climate', 'outdoor'] },
  { key: 'thermometer', label: 'Temperature', icon: Thermometer, keywords: ['iot', 'sensor', 'weather', 'heat', 'hvac'] },
  { key: 'droplets', label: 'Water', icon: Droplets, keywords: ['humidity', 'rain', 'hydration', 'sensor'] },
  { key: 'wind', label: 'Wind', icon: Wind, keywords: ['air', 'aqi', 'weather', 'energy'] },
  { key: 'waves', label: 'Waves', icon: Waves, keywords: ['surf', 'ocean', 'tide', 'flow', 'audio'] },
  { key: 'mountain', label: 'Mountain', icon: Mountain, keywords: ['peak', 'summit', 'outdoor', 'hiking'] },
  { key: 'leaf', label: 'Leaf', icon: Leaf, keywords: ['eco', 'carbon', 'green', 'sustainability', 'garden'] },
  { key: 'sprout', label: 'Sprout', icon: Sprout, keywords: ['growth', 'seed', 'garden', 'plants', 'early'] },
  { key: 'fuel', label: 'Fuel', icon: Fuel, keywords: ['gas', 'energy', 'ev', 'usage', 'burn'] },
  { key: 'battery-charging', label: 'Battery', icon: BatteryCharging, keywords: ['power', 'energy', 'ev', 'solar', 'ups'] },
  { key: 'umbrella', label: 'Umbrella', icon: Umbrella, keywords: ['insurance', 'rain', 'protection', 'coverage'] },

  // Health, lifestyle & media
  { key: 'heart', label: 'Heart', icon: Heart, keywords: ['favorite', 'health', 'likes', 'love', 'nps'] },
  { key: 'heart-pulse', label: 'Health pulse', icon: HeartPulse, keywords: ['fitness', 'vitals', 'biometrics', 'medical'] },
  { key: 'dumbbell', label: 'Fitness', icon: Dumbbell, keywords: ['workout', 'gym', 'training', 'health'] },
  { key: 'coffee', label: 'Coffee', icon: Coffee, keywords: ['morning', 'daily', 'briefing', 'standup'] },
  { key: 'utensils', label: 'Food', icon: Utensils, keywords: ['meals', 'nutrition', 'restaurant', 'dining'] },
  { key: 'star', label: 'Star', icon: Star, keywords: ['favorite', 'rating', 'reviews', 'github', 'top'] },
  { key: 'trophy', label: 'Trophy', icon: Trophy, keywords: ['leaderboard', 'wins', 'awards', 'sports'] },
  { key: 'award', label: 'Award', icon: Award, keywords: ['badge', 'certification', 'quality', 'top'] },
  { key: 'crown', label: 'Crown', icon: Crown, keywords: ['vip', 'enterprise', 'leader', 'exec'] },
  { key: 'gem', label: 'Gem', icon: Gem, keywords: ['premium', 'value', 'ruby', 'treasure'] },
  { key: 'palette', label: 'Palette', icon: Palette, keywords: ['design', 'brand', 'art', 'creative'] },
  { key: 'camera', label: 'Camera', icon: Camera, keywords: ['photos', 'media', 'cctv', 'vision'] },
  { key: 'aperture', label: 'Aperture', icon: Aperture, keywords: ['lens', 'photo', 'focus', 'media'] },
  { key: 'image', label: 'Image', icon: Image, keywords: ['gallery', 'assets', 'media', 'visual'] },
  { key: 'video', label: 'Video', icon: Video, keywords: ['youtube', 'stream', 'calls', 'media'] },
  { key: 'film', label: 'Film', icon: Film, keywords: ['movies', 'production', 'media', 'content'] },
  { key: 'tv', label: 'TV', icon: Tv, keywords: ['kiosk', 'wallboard', 'screen', 'media'] },
  { key: 'airplay', label: 'Airplay', icon: Airplay, keywords: ['cast', 'display', 'screen', 'stream'] },
  { key: 'play', label: 'Play', icon: Play, keywords: ['media', 'stream', 'active', 'run'] },
  { key: 'music', label: 'Music', icon: Music, keywords: ['spotify', 'audio', 'playlist', 'sound'] },
  { key: 'headphones', label: 'Headphones', icon: Headphones, keywords: ['audio', 'podcast', 'support', 'music'] },
  { key: 'mic', label: 'Microphone', icon: Mic, keywords: ['voice', 'podcast', 'recording', 'meeting'] },
  { key: 'podcast', label: 'Podcast', icon: Podcast, keywords: ['broadcast', 'audio', 'episodes', 'feed'] },
  { key: 'gamepad-2', label: 'Gaming', icon: Gamepad2, keywords: ['games', 'steam', 'play', 'esports'] },
  { key: 'qr-code', label: 'QR code', icon: QrCode, keywords: ['scan', 'link', 'inventory', 'checkin'] },
]

const ICON_BY_KEY = new Map<string, LucideIcon>(DECK_PIN_ICONS.map((e) => [e.key, e.icon]))

/** Also accept PascalCase / underscore variants defensively (e.g. `LayoutDashboard` → `layout-dashboard`). */
function normalizeIconKey(raw: string): string {
  return raw
    .trim()
    .replace(/([a-z0-9])([A-Z])/g, '$1-$2')
    .replace(/[_\s]+/g, '-')
    .toLowerCase()
}

/** Resolve a Deck pin icon key to its Lucide component, falling back to `LayoutDashboard`. */
export function deckPinIcon(key?: string | null): LucideIcon {
  if (!key) return LayoutDashboard
  return ICON_BY_KEY.get(key) ?? ICON_BY_KEY.get(normalizeIconKey(key)) ?? LayoutDashboard
}

/** Search the curated Deck pin icon catalog by key, display label, or keywords (all tokens must match). */
export function searchDeckPinIcons(query: string): readonly DeckPinIconEntry[] {
  const tokens = query
    .trim()
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean)
  if (tokens.length === 0) return DECK_PIN_ICONS
  return DECK_PIN_ICONS.filter((entry) => {
    const haystack = `${entry.key} ${entry.label} ${entry.keywords.join(' ')}`.toLowerCase()
    return tokens.every((tok) => haystack.includes(tok))
  })
}

/** Accent colour palette keys reused from `project-style.ts` (mineral `--project-*` tokens). */
export const deckPinColors = (): readonly string[] => Object.keys(COLORS)

/** Resolve a Deck pin accent colour key to its Tailwind text token (or undefined for default/neutral). */
export function deckPinColorClass(color?: string | null): string | undefined {
  if (!color) return undefined
  const resolved = LEGACY_COLORS[color] ?? color
  return COLORS[resolved]
}

/** Resolve a Deck pin accent colour key to its swatch background class (or undefined for neutral). */
export function deckPinSwatchClass(color: string): string {
  const resolved = LEGACY_COLORS[color] ?? color
  return `bg-project-${resolved}`
}

/** Return pinned decks sorted deterministically by `pin.order`, then title, then id. */
export function sortPinnedDecks(decks: readonly DeckSummary[]): DeckSummary[] {
  return decks
    .filter((d): d is DeckSummary & { pin: NonNullable<DeckSummary['pin']> } => d.pin != null)
    .slice()
    .sort((a, b) => {
      if (a.pin.order !== b.pin.order) return a.pin.order - b.pin.order
      const titleCmp = (a.pin.label || a.title || '').localeCompare(b.pin.label || b.title || '')
      if (titleCmp !== 0) return titleCmp
      return a.id.localeCompare(b.id)
    })
}

/** Effective sidebar display label for a pinned Deck (custom override or Deck title). */
export function deckPinDisplayLabel(deck: Pick<DeckSummary, 'title' | 'pin'>): string {
  const custom = deck.pin?.label?.trim()
  if (custom) return custom
  return deck.title?.trim() || 'Untitled Deck'
}
