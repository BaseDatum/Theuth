using Microsoft.UI.Dispatching;
using Microsoft.UI.Text;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Documents;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Theuth.Companion.Core;
using Theuth.Companion.Interop;
using Theuth.Companion.PointAndSay;
using Windows.Graphics;
using Windows.Win32;
using Windows.Win32.Foundation;
using Windows.Win32.UI.WindowsAndMessaging;

namespace Theuth.Companion.Ui;

/// <summary>The card's colour of state (§12.4: the failed colour, the amber approval box, the accent while working).</summary>
internal enum CardTone
{
    Normal,
    Working,
    Success,
    Caution,
    Failed,
}

/// <summary>One action button of a card (W153D: Copy · Try again · Open in theuth; Replace · Discard). <see cref="Cap"/> = its key cap.</summary>
internal sealed record CardButton(string Id, string Label, string? Cap = null, bool Primary = false);

/// <summary>A command step row as the card draws it (§10.3): verb · text, green/red when returned, a ring on the running row.</summary>
internal sealed record CardStepRow(string Verb, string Text, StepStatus Status, string? Note = null);

/// <summary>R1: one row of the Ctrl+L list (who · one line of the answer · age).</summary>
internal sealed record CardListRow(string Who, string Text, string Age);

/// <summary>The amber approval box (§10.6).</summary>
internal sealed record CardApprovalBox(string Question, string RiskLine, string? Context, string? Line, bool Answered);

/// <summary>
/// What <see cref="AnswerCardWindow"/> shows — one content model for the voice key's and the command key's answers, the Ask bar's, and
/// (PIN-C) W153D's failure card and rewrite panel. Collapsed shows <see cref="Collapsed"/> (or the first lines of <see cref="Body"/>);
/// expanded shows <see cref="Request"/>, the markdown <see cref="Body"/>, steps, tool chips and the follow-up field.
/// </summary>
internal sealed record AnswerCardContent
{
    public string Title { get; init; } = "theuth desk";

    /// <summary>"replied just now" · "2 of 3" · "done · 6 s".</summary>
    public string? Subtitle { get; init; }

    /// <summary>The thread position dots (§12.2); drawn when <see cref="ThreadCount"/> &gt; 1.</summary>
    public int ThreadIndex { get; init; }

    public int ThreadCount { get; init; }

    /// <summary>The request in quotes (expanded).</summary>
    public string? Request { get; init; }

    /// <summary>Markdown (lists, headings, fenced code, inline marks) — <see cref="AnswerMarkdown"/>.</summary>
    public string Body { get; init; } = "";

    /// <summary>The collapsed form's two lines (<c>AskReply.FirstTwoLines</c>); "" = the first lines of <see cref="Body"/>.</summary>
    public string Collapsed { get; init; } = "";

    /// <summary>The phase's copy ("thinking · code_refs · 4 s", "couldn't reply — …").</summary>
    public string Status { get; init; } = "";

    public CardTone Tone { get; init; }

    /// <summary>The status line pulses (thinking never looks frozen, §12.4).</summary>
    public bool Busy { get; init; }

    /// <summary>192w P3: the model's reasoning — a live "Thinking" section in place of the bare spinner, then "Thought for N s"; null when none came.</summary>
    public ThinkingView? Thinking { get; init; }

    public IReadOnlyList<ToolChip> Chips { get; init; } = Array.Empty<ToolChip>();

    public IReadOnlyList<CardStepRow> Steps { get; init; } = Array.Empty<CardStepRow>();

    /// <summary>The command summary line under done ("4 steps  ls · mkdir/mv · ls · applescript").</summary>
    public string? StepSummary { get; init; }

    public CardApprovalBox? Approval { get; init; }

    public IReadOnlyList<CardButton> Actions { get; init; } = Array.Empty<CardButton>();

    /// <summary>The key hints line ("Enter expand · O open · Esc").</summary>
    public string? Footer { get; init; }

    /// <summary>Show the follow-up field when expanded (§12.2 "follow up in place").</summary>
    public bool FollowUp { get; init; }

    public string FollowUpHint { get; init; } = "follow up…";

    /// <summary>The speaker glyph (149s): our answer is being read aloud; a click stops it.</summary>
    public bool Speaking { get; init; }

    /// <summary>189w D4: <see cref="Body"/> is still arriving — the markdown renderer shows the last block's unclosed marks as closed.</summary>
    public bool Streaming { get; init; }

    /// <summary>"O open": the desk session (<c>theuth://c/&lt;desk&gt;</c>).</summary>
    public string? OpenUrl { get; init; }

    /// <summary>R1 (the Mac's ⌘L): the last answers; null = the card, not the list.</summary>
    public IReadOnlyList<CardListRow>? ListRows { get; init; }

    public int ListSelected { get; init; }
}

/// <summary>
/// 153 §12.1–§12.3, §12.7 (D12): the ONE answer card window — a <see cref="ToolWindow"/> sibling of the island with the two anatomies:
/// collapsed (the receipt's two lines + key caps) and expanded (440 × ≤ 70 % of the display's visible height, scrolling inside:
/// the request, the markdown answer, command steps, tool chips, the follow-up field). It sits in the island area of the display under
/// the pointer when <see cref="Begin"/> ran (149 island fix P / §18 Q9 — it never moves mid-gesture) and resizes in place. Hides are
/// generation-checked: <see cref="Hide"/> ignores a generation older than the latest <see cref="Begin"/>. Shown without activation;
/// <see cref="TakeKey"/> (a click, an expand, an approval box) makes it key so ⏎ / O / J / K / Ctrl+L / ⎋ arrive as
/// <see cref="KeyIntent"/> (<see cref="CardKeys"/>). The markdown renders through <see cref="AnswerMarkdown"/> into TextBlocks (the
/// §12.2 RichTextBlock fallback: the Community Toolkit's MarkdownTextBlock is not referenced by the 134 build).
/// <para>PIN-C API: <see cref="Shared"/>, <see cref="Begin"/>, <see cref="Present"/>, <see cref="Hide"/>, <see cref="Expanded"/> /
/// <see cref="SetExpanded"/>, <see cref="TakeKey"/>, events <see cref="KeyIntent"/>, <see cref="ActionInvoked"/>,
/// <see cref="FollowUpSubmitted"/>, <see cref="ExpandedChanged"/>, <see cref="Dismissed"/>, <see cref="SpeakerClicked"/>.</para>
/// UIA: <c>answer-card</c>, <c>answer-card-title</c>, <c>answer-card-status</c>, <c>answer-card-body</c>, <c>answer-card-step-&lt;n&gt;</c>,
/// <c>answer-card-approval</c>, <c>answer-card-approve</c>, <c>answer-card-deny</c>, <c>answer-card-chip-&lt;n&gt;</c>,
/// <c>answer-card-followup</c>, <c>answer-card-action-&lt;id&gt;</c>, <c>answer-card-close</c>.
/// </summary>
internal sealed partial class AnswerCardWindow : ToolWindow
{
    public const double CardWidth = 440;
    public const double MaxScreenShare = 0.70;

    private static AnswerCardWindow? shared;
    private readonly UserControl host;
    private readonly Border shell;
    private readonly StackPanel content;
    private readonly Border headerSlot = new();
    private readonly Border listSlot = new() { Visibility = Visibility.Collapsed };
    private readonly TextBlock requestBlock = new() { FontSize = 13, FontStyle = global::Windows.UI.Text.FontStyle.Italic, TextWrapping = TextWrapping.Wrap, MaxLines = 3, Visibility = Visibility.Collapsed };
    private readonly Border stepsSlot = new() { Visibility = Visibility.Collapsed };
    private readonly Border approvalSlot = new() { Visibility = Visibility.Collapsed };
    private readonly ThinkingSection thinkingSection;
    private readonly MarkdownView markdownView;
    private readonly ScrollViewer bodyScroll;
    private readonly TextBlock collapsedBody = new() { FontSize = 13.5, TextWrapping = TextWrapping.Wrap, MaxLines = 2, TextTrimming = TextTrimming.CharacterEllipsis, Visibility = Visibility.Collapsed };
    private readonly TextBlock stepSummaryBlock = new() { FontSize = 12, TextTrimming = TextTrimming.CharacterEllipsis, Visibility = Visibility.Collapsed };
    private readonly Border chipsSlot = new() { Visibility = Visibility.Collapsed };
    private readonly Border statusSlot = new() { Visibility = Visibility.Collapsed };
    private readonly TextBox followUpBox = new() { AcceptsReturn = false, FontSize = 13, Visibility = Visibility.Collapsed };
    private readonly Border actionsSlot = new() { Visibility = Visibility.Collapsed };
    private readonly TextBlock footerBlock = new() { FontSize = 11.5, TextWrapping = TextWrapping.Wrap, Visibility = Visibility.Collapsed };

    private AnswerCardContent model = new();
    private AnswerCardContent? rendered;
    private ElementTheme? renderedTheme;
    private bool? renderedExpanded;
    private ScreenMonitor? anchor;
    private HWND previousForeground;
    private bool followTail = true;
    private double lastScrollable;
    private string? material;
    private bool shownOnce;

    private AnswerCardWindow()
        : base("theuth answer", WINDOW_EX_STYLE.WS_EX_NOACTIVATE, excludeFromCapture: !Flags.Shareable)
    {
        // Persistent visual tree: stream ticks update only the changed slots (MarkdownView diffs in place, followUpBox keeps focus).
        content = new StackPanel { Spacing = 6, VerticalAlignment = VerticalAlignment.Top };
        content.SizeChanged += (_, e) => { if (Math.Abs(e.NewSize.Height - e.PreviousSize.Height) >= 1) Place(); };

        thinkingSection = new ThinkingSection(() => host!.ActualTheme);
        thinkingSection.Visibility = Visibility.Collapsed;
        thinkingSection.Toggled += _ => Place();

        markdownView = new MarkdownView(() => host!.ActualTheme, 13.5)
        {
            PictureWidth = () => CardWidth - 28 - 14,
            RasterScale = () => host?.XamlRoot?.RasterizationScale ?? 1,
        };
        markdownView.OpenRequested += () => { if (model.OpenUrl is { } url) _ = Links.Open(new Uri(url)); };
        markdownView.PictureChanged += () => Place();
        AutomationProperties.SetAutomationId(markdownView, "answer-card-body");

        bodyScroll = new ScrollViewer
        {
            Content = markdownView,
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled,
            Visibility = Visibility.Collapsed,
        };
        bodyScroll.ViewChanged += (_, e) =>
        {
            if (e.IsIntermediate) return;
            if (Math.Abs(bodyScroll.ScrollableHeight - lastScrollable) > 0.5)
            {
                lastScrollable = bodyScroll.ScrollableHeight;
                return;
            }
            followTail = bodyScroll.VerticalOffset >= bodyScroll.ScrollableHeight - 24;
        };
        markdownView.SizeChanged += (_, _) =>
        {
            Place();
            if (followTail && model.Streaming && bodyScroll.Visibility == Visibility.Visible)
            {
                bodyScroll.UpdateLayout();
                lastScrollable = bodyScroll.ScrollableHeight;
                bodyScroll.ChangeView(null, bodyScroll.ScrollableHeight, null, disableAnimation: true);
            }
        };

        AutomationProperties.SetAutomationId(followUpBox, "answer-card-followup");
        AutomationProperties.SetName(followUpBox, "Follow up");

        content.Children.Add(headerSlot);
        content.Children.Add(listSlot);
        content.Children.Add(requestBlock);
        content.Children.Add(stepsSlot);
        content.Children.Add(approvalSlot);
        content.Children.Add(thinkingSection);
        content.Children.Add(bodyScroll);
        content.Children.Add(collapsedBody);
        content.Children.Add(stepSummaryBlock);
        content.Children.Add(chipsSlot);
        content.Children.Add(statusSlot);
        content.Children.Add(followUpBox);
        content.Children.Add(actionsSlot);
        content.Children.Add(footerBlock);

        shell = new Border { Padding = new Thickness(14, 10, 14, 12), Child = content };
        host = new UserControl { Content = shell, IsTabStop = true, UseSystemFocusVisuals = false };
        AutomationProperties.SetAutomationId(host, "answer-card");
        AutomationProperties.SetName(host, "theuth answer");
        host.PreviewKeyDown += OnKey;
        host.PointerWheelChanged += (_, e) =>
        {
            // §12.2: "any scroll" expands the collapsed card.
            if (!Expanded && IsShown) { SetExpanded(Generation, true); e.Handled = true; }
        };
        host.Tapped += (_, e) =>
        {
            if (e.OriginalSource is TextBox) return;
            TakeKey();
        };
        Content = host;
        if (!Shape.RoundCorners(Hwnd)) Log.Write("answer-card: DWM rounded corners unavailable (rectangular)");
        material = FrameworkBackdrop.Apply(this, "answer-card");
        Theme.Follow(host, () =>
        {
            FrameworkBackdrop.ImmersiveDark(Hwnd, host.ActualTheme);
            markdownView.Retheme();
            thinkingSection.Retheme();
            renderedTheme = null;
            if (IsShown) Render();
        });
        FrameworkBackdrop.ImmersiveDark(Hwnd, host.ActualTheme);
    }

    /// <summary>The one instance (created on first use on the UI thread).</summary>
    public static AnswerCardWindow Shared() => shared ??= new AnswerCardWindow();

    /// <summary>192w P2: the pictures of the replies on screen (the Store's cache): every closed picture fence of the answer asks it for its PNG. Set once at startup.</summary>
    public static PictureCache? Pictures { get; set; }

    /// <summary>The instance if one was created.</summary>
    public static AnswerCardWindow? Instance => shared;

    /// <summary>The latest <see cref="Begin"/>'s number; a hide or present for an older one is ignored.</summary>
    public int Generation { get; private set; }

    /// <summary>Who began the current generation (<c>voice</c>, <c>command</c>, <c>ask</c>, <c>anyapp-failure</c>, <c>rewrite</c>…), for the log.</summary>
    public string Owner { get; private set; } = "";

    public bool Expanded { get; private set; }

    public AnswerCardContent Model => model;

    /// <summary>A card key while the card is key (<see cref="CardKeys.IntentFor"/>): (generation, intent).</summary>
    public event Action<int, CardKeyIntent>? KeyIntent;

    /// <summary>A <see cref="CardButton"/> was clicked, or the approval box's Yes/No (<c>approve</c> / <c>deny</c>): (generation, id).</summary>
    public event Action<int, string>? ActionInvoked;

    /// <summary>⏎ in the follow-up field: (generation, text).</summary>
    public event Action<int, string>? FollowUpSubmitted;

    /// <summary>Expanded or collapsed by a click, a scroll or a key: (generation, expanded).</summary>
    public event Action<int, bool>? ExpandedChanged;

    /// <summary>The ✕ / Esc cap was clicked: (generation).</summary>
    public event Action<int>? Dismissed;

    /// <summary>The speaker glyph was clicked ("click to stop").</summary>
    public event Action<int>? SpeakerClicked;

    /// <summary>
    /// A new card generation: older hides become no-ops; the card will sit in the island area of the display under the pointer NOW
    /// (§18 Q9: chosen at press, fixed for the gesture). <paramref name="keepPlace"/> keeps the current display (a follow-up in place).
    /// </summary>
    public int Begin(string owner, bool keepPlace = false)
    {
        Generation++;
        Owner = owner;
        rendered = null;
        followTail = true;
        markdownView.Pictures = Pictures;
        markdownView.Reset();
        thinkingSection.Reset();
        followUpBox.Text = "";
        if (!IsShown)
        {
            var fg = PInvoke.GetForegroundWindow();
            if (!fg.IsNull && fg != Hwnd && !Win32.IsOurs(fg)) previousForeground = fg;
        }
        if (!keepPlace || anchor is null)
        {
            var all = ScreenMonitor.All();
            anchor = PInvoke.GetCursorPos(out var p) ? ScreenMonitor.At(all, p.X, p.Y) : ScreenMonitor.At(all, 0, 0);
        }
        return Generation;
    }

    /// <summary>Render <paramref name="c"/> for <paramref name="generation"/> (ignored when stale) and show it without taking focus.</summary>
    public bool Present(int generation, AnswerCardContent c, bool? expanded = null)
    {
        if (generation != Generation) return false;
        model = c;
        if (expanded is { } e) Expanded = e;
        Render();
        if (!IsShown)
        {
            ShowPassive();
            if (!shownOnce) { shownOnce = true; Log.Write($"answer-card: first show ({material ?? "solid"}) owner={Owner}"); }
        }
        return true;
    }

    /// <summary>Generation-checked hide (§12.4): false when <paramref name="generation"/> is older than the latest <see cref="Begin"/>. Restores prior foreground on Esc / explicit <paramref name="returnFocus"/>.</summary>
    public bool Hide(int generation, string why = "hide", bool returnFocus = false)
    {
        if (generation != Generation)
        {
            Log.Write($"answer-card: hide({generation}, {why}) ignored — generation {Generation} is newer");
            return false;
        }
        var prev = previousForeground;
        previousForeground = default;
        if (IsShown)
        {
            bool wasForeground = IsForeground;
            HideWindow();
            bool restore = returnFocus || why.Contains("esc", StringComparison.OrdinalIgnoreCase);
            if (wasForeground)
            {
                Log.Write($"answer-card: hidden while key ({why})");
                if (restore && !prev.IsNull) Win32.Foreground(prev);
            }
        }
        Expanded = false;
        rendered = null;
        markdownView.Reset();
        thinkingSection.Reset();
        followUpBox.Text = "";
        return true;
    }

    public void SetExpanded(int generation, bool expanded)
    {
        if (generation != Generation || Expanded == expanded) return;
        Expanded = expanded;
        Render();
        if (expanded) TakeKey();
        Log.Write($"answer-card: {(expanded ? "expanded" : "collapsed")} owner={Owner} gen={generation}");
        ExpandedChanged?.Invoke(generation, expanded);
    }

    /// <summary>Make the card key (keys arrive here); false when Windows refused the foreground (clicks and voice still work).</summary>
    public bool TakeKey()
    {
        if (!IsShown) return false;
        if (previousForeground.IsNull)
        {
            var fg = PInvoke.GetForegroundWindow();
            if (!fg.IsNull && fg != Hwnd && !Win32.IsOurs(fg)) previousForeground = fg;
        }
        bool ok = ShowActive();
        host.Focus(FocusState.Programmatic);
        if (!ok) Log.Write("answer-card: Windows refused the foreground — the card answers clicks (and voice) until clicked");
        return ok;
    }

    /// <summary>153 probes: the card's XAML rendered to a PNG (the tree itself — capture exclusion does not blank it).</summary>
    public async Task<bool> CapturePng(string path)
    {
        if (!IsShown) return false;
        var before = shell.Background;
        try
        {
            // The window's Mica/Acrylic sits behind a transparent tree; paint the theme's solid base for the PNG only.
            shell.Background = Theme.Brush(NativeLook.SolidBackgroundBase, host.ActualTheme);
            await Task.Delay(50);
            await XamlPng.Write(shell, path);
            return true;
        }
        catch (Exception e)
        {
            Log.Write($"answer-card: capture {path} failed: {e.GetType().Name}: {e.Message}");
            return false;
        }
        finally
        {
            shell.Background = before;
        }
    }

    /// <summary>
    /// The island's rect while it shows its own (meeting) content on screen: the card sits directly below it instead of over it
    /// (the Mac's <c>IslandArea.frame</c> passes the shown island to <c>IslandModel.pillFrame</c>). Null = nothing to avoid.
    /// </summary>
    public Func<RectInt32?>? AvoidRect { get; set; }

    private int ncW, ncH; // learned: window px beyond the client (outer − ClientSize)

    /// <summary>Whether the follow-up field has focus (letters are text there).</summary>
    public bool FollowUpFocused => followUpBox.Visibility == Visibility.Visible && followUpBox.FocusState != FocusState.Unfocused;

    protected override void OnCloseRequested() => Dismissed?.Invoke(Generation);

    private void OnKey(object sender, KeyRoutedEventArgs e)
    {
        var press = KeyInput.From(e);
        var ctx = new CardKeyContext(model.Approval is { Answered: false }, Expanded, model.Busy && model.Approval is null, model.Speaking, FollowUpFocused, model.ListRows is not null);
        var intent = CardKeys.IntentFor(press, ctx);
        if (intent == CardKeyIntent.None) return;
        if (intent == CardKeyIntent.SendFollowUp)
        {
            var text = (followUpBox.Text ?? "").Trim();
            if (text.Length == 0) return;
            e.Handled = true;
            followUpBox.Text = "";
            FollowUpSubmitted?.Invoke(Generation, text);
            return;
        }
        e.Handled = true;
        if (intent == CardKeyIntent.ToggleExpand) { SetExpanded(Generation, !Expanded); return; }
        if (intent == CardKeyIntent.Collapse) { SetExpanded(Generation, false); return; }
        KeyIntent?.Invoke(Generation, intent);
    }

    // MARK: incremental render (updates only the slots that changed; MarkdownView diffs in place)

    private void Render()
    {
        var theme = host.ActualTheme;
        bool themeChanged = renderedTheme != theme;
        bool expandedChanged = renderedExpanded != Expanded;
        var prev = rendered;
        var c = model;

        host.Background = SystemBackdrop is null ? Theme.Brush(NativeLook.SolidBackgroundBase, theme) : Theme.Transparent;
        host.Foreground = Theme.Brush(NativeLook.TextPrimary, theme);

        bool headerChanged = themeChanged || prev is null
            || prev.Title != c.Title || prev.Subtitle != c.Subtitle || prev.ThreadIndex != c.ThreadIndex
            || prev.ThreadCount != c.ThreadCount || prev.Speaking != c.Speaking;
        if (headerChanged) headerSlot.Child = Header(c, theme);

        if (c.ListRows is { } rows)
        {
            bool listChanged = themeChanged || prev?.ListRows is null || prev.ListSelected != c.ListSelected || !ReferenceEquals(prev.ListRows, rows);
            if (listChanged) listSlot.Child = ListView(rows, c.ListSelected, theme);
            listSlot.Visibility = Visibility.Visible;
            requestBlock.Visibility = Visibility.Collapsed;
            stepsSlot.Visibility = Visibility.Collapsed;
            approvalSlot.Visibility = Visibility.Collapsed;
            thinkingSection.Visibility = Visibility.Collapsed;
            bodyScroll.Visibility = Visibility.Collapsed;
            collapsedBody.Visibility = Visibility.Collapsed;
            stepSummaryBlock.Visibility = Visibility.Collapsed;
            chipsSlot.Visibility = Visibility.Collapsed;
            statusSlot.Visibility = Visibility.Collapsed;
            followUpBox.Visibility = Visibility.Collapsed;
            actionsSlot.Visibility = Visibility.Collapsed;
            UpdateFooter(c.Footer, theme);
            rendered = c;
            renderedTheme = theme;
            renderedExpanded = Expanded;
            Place();
            int gen = Generation;
            DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () => { if (gen == Generation && model.ListRows is not null) Place(); });
            return;
        }

        listSlot.Visibility = Visibility.Collapsed;

        if (Expanded && c.Request is { Length: > 0 } req)
        {
            requestBlock.Text = $"“{req}”";
            requestBlock.Foreground = Theme.Brush(NativeLook.TextSecondary, theme);
            requestBlock.Visibility = Visibility.Visible;
        }
        else requestBlock.Visibility = Visibility.Collapsed;

        if (c.Steps.Count > 0)
        {
            if (themeChanged || prev is null || !SeqEqual(prev.Steps, c.Steps)) stepsSlot.Child = Steps(c, theme);
            stepsSlot.Visibility = Visibility.Visible;
        }
        else stepsSlot.Visibility = Visibility.Collapsed;

        if (c.Approval is { } box)
        {
            if (themeChanged || prev?.Approval != box) approvalSlot.Child = Approval(box, theme);
            approvalSlot.Visibility = Visibility.Visible;
        }
        else approvalSlot.Visibility = Visibility.Collapsed;

        if (c.Thinking is { } thought)
        {
            thinkingSection.Set(thought);
            thinkingSection.Visibility = Visibility.Visible;
        }
        else thinkingSection.Visibility = Visibility.Collapsed;

        var bodyText = Expanded ? c.Body : (c.Collapsed.Length > 0 ? c.Collapsed : c.Body);
        if (bodyText.Length > 0)
        {
            if (Expanded)
            {
                collapsedBody.Visibility = Visibility.Collapsed;
                AutomationProperties.SetAutomationId(collapsedBody, "");
                AutomationProperties.SetAutomationId(markdownView, "answer-card-body");
                markdownView.Pictures = Pictures;
                bodyScroll.MaxHeight = Math.Max(120, MaxBodyHeight());
                bodyScroll.Visibility = Visibility.Visible;
                if (themeChanged || expandedChanged || prev is null || prev.Body != c.Body || prev.Streaming != c.Streaming)
                    markdownView.Set(bodyText, c.Streaming);
            }
            else
            {
                bodyScroll.Visibility = Visibility.Collapsed;
                AutomationProperties.SetAutomationId(markdownView, "");
                AutomationProperties.SetAutomationId(collapsedBody, "answer-card-body");
                collapsedBody.Text = bodyText;
                collapsedBody.Foreground = Theme.Brush(NativeLook.TextPrimary, theme);
                collapsedBody.Visibility = Visibility.Visible;
            }
        }
        else
        {
            bodyScroll.Visibility = Visibility.Collapsed;
            collapsedBody.Visibility = Visibility.Collapsed;
        }

        if (c.StepSummary is { Length: > 0 } sum)
        {
            stepSummaryBlock.Text = sum;
            stepSummaryBlock.Foreground = Theme.Brush(NativeLook.TextTertiary, theme);
            stepSummaryBlock.Visibility = Visibility.Visible;
        }
        else stepSummaryBlock.Visibility = Visibility.Collapsed;

        if (c.Chips.Count > 0 && (Expanded || c.Busy))
        {
            if (themeChanged || prev is null || !SeqEqual(prev.Chips, c.Chips) || prev.OpenUrl != c.OpenUrl) chipsSlot.Child = Chips(c, theme);
            chipsSlot.Visibility = Visibility.Visible;
        }
        else chipsSlot.Visibility = Visibility.Collapsed;

        if (c.Status.Length > 0)
        {
            if (themeChanged || prev is null || prev.Status != c.Status || prev.Tone != c.Tone || prev.Busy != c.Busy || (prev.Thinking?.Active ?? false) != (c.Thinking?.Active ?? false))
                statusSlot.Child = Status(c, theme);
            statusSlot.Visibility = Visibility.Visible;
        }
        else statusSlot.Visibility = Visibility.Collapsed;

        if (Expanded && c.FollowUp)
        {
            followUpBox.PlaceholderText = c.FollowUpHint;
            followUpBox.Visibility = Visibility.Visible;
        }
        else followUpBox.Visibility = Visibility.Collapsed;

        if (c.Actions.Count > 0)
        {
            if (themeChanged || prev is null || !SeqEqual(prev.Actions, c.Actions)) actionsSlot.Child = ActionsRow(c, theme);
            actionsSlot.Visibility = Visibility.Visible;
        }
        else actionsSlot.Visibility = Visibility.Collapsed;

        UpdateFooter(c.Footer, theme);
        rendered = c;
        renderedTheme = theme;
        renderedExpanded = Expanded;
        Place();
    }

    private void UpdateFooter(string? footer, ElementTheme theme)
    {
        if (footer is { Length: > 0 })
        {
            footerBlock.Text = footer;
            footerBlock.Foreground = Theme.Brush(NativeLook.TextTertiary, theme);
            footerBlock.Visibility = Visibility.Visible;
        }
        else footerBlock.Visibility = Visibility.Collapsed;
    }

    private static bool SeqEqual<T>(IReadOnlyList<T> a, IReadOnlyList<T> b)
    {
        if (ReferenceEquals(a, b)) return true;
        if (a.Count != b.Count) return false;
        var eq = EqualityComparer<T>.Default;
        for (int i = 0; i < a.Count; i++) if (!eq.Equals(a[i], b[i])) return false;
        return true;
    }

    private FrameworkElement ListView(IReadOnlyList<CardListRow> rows, int selected, ElementTheme theme)
    {
        var panel = new StackPanel { Spacing = 2 };
        AutomationProperties.SetAutomationId(panel, "answer-card-list");
        panel.Children.Add(Text(AnswerCardList.Title, 12, NativeLook.TextTertiary, FontWeights.SemiBold));
        if (rows.Count == 0) panel.Children.Add(Text(AnswerCardList.EmptyLine, 13, NativeLook.TextTertiary));
        for (int i = 0; i < rows.Count; i++)
        {
            int index = i;
            var r = rows[i];
            // A fixed row height keeps the window's measure exact even when a glyph (✓, “ ”) loads a fallback font after the first pass.
            var grid = new Grid { ColumnSpacing = 8, Height = 26, Padding = new Thickness(4, 0, 4, 0), CornerRadius = CardChrome.ControlRadius };
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(72) });
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            if (i == selected) grid.Background = Theme.Brush(NativeLook.SubtleFillSecondary, theme);
            else grid.Background = Theme.Transparent;
            grid.Children.Add(Text(r.Who, 12, NativeLook.TextSecondary, FontWeights.SemiBold));
            var t = Text(r.Text, 13, NativeLook.TextPrimary);
            Grid.SetColumn(t, 1);
            grid.Children.Add(t);
            var age = Text(r.Age, 11.5, NativeLook.TextTertiary);
            Grid.SetColumn(age, 2);
            grid.Children.Add(age);
            grid.Tapped += (_, e) => { e.Handled = true; ActionInvoked?.Invoke(Generation, $"pick:{index}"); };
            AutomationProperties.SetAutomationId(grid, $"answer-card-list-row-{i + 1}");
            AutomationProperties.SetName(grid, $"{r.Who}: {r.Text}");
            panel.Children.Add(grid);
        }
        return panel;
    }

    private FrameworkElement Header(AnswerCardContent c, ElementTheme theme)
    {
        var row = new Grid { ColumnSpacing = 8 };
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        var left = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8, VerticalAlignment = VerticalAlignment.Center };
        var title = Text(c.Title, 12.5, NativeLook.TextPrimary, FontWeights.SemiBold);
        AutomationProperties.SetAutomationId(title, "answer-card-title");
        left.Children.Add(title);
        if (c.Subtitle is { Length: > 0 } sub) left.Children.Add(Text("· " + sub, 12, NativeLook.TextSecondary));
        if (c.ThreadCount > 1) left.Children.Add(CardChrome.PositionDots(theme, c.ThreadIndex + 1, c.ThreadCount));
        row.Children.Add(left);
        var right = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 6 };
        if (c.Speaking)
        {
            var speaker = new Button { Content = Theme.Icon(NativeLook.Glyph.Volume, theme, NativeLook.AccentText, 13), Padding = new Thickness(6, 3, 6, 3), MinWidth = 0, MinHeight = 0, BorderThickness = new Thickness(0), Background = Theme.Transparent };
            ToolTipService.SetToolTip(speaker, "click to stop");
            AutomationProperties.SetName(speaker, "Stop reading aloud");
            AutomationProperties.SetAutomationId(speaker, "answer-card-speaker");
            speaker.Click += (_, _) => SpeakerClicked?.Invoke(Generation);
            right.Children.Add(speaker);
        }
        right.Children.Add(CardChrome.KeyCapButton(theme, null, "Esc", () => Dismissed?.Invoke(Generation), "answer-card-close"));
        Grid.SetColumn(right, 1);
        row.Children.Add(right);
        return row;
    }

    private FrameworkElement Steps(AnswerCardContent c, ElementTheme theme)
    {
        var list = new StackPanel { Spacing = 2 };
        AutomationProperties.SetAutomationId(list, "answer-card-steps");
        int n = 0;
        foreach (var s in c.Steps)
        {
            var row = new Grid { ColumnSpacing = 10 };
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(72) });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            string key = s.Status switch
            {
                StepStatus.Ok => NativeLook.Success,
                StepStatus.Failed or StepStatus.Denied => NativeLook.Critical,
                StepStatus.Running => NativeLook.AccentText,
                _ => NativeLook.TextTertiary,
            };
            var verb = Text(s.Verb, 12, key, FontWeights.SemiBold);
            row.Children.Add(verb);
            var text = Text(s.Note is { Length: > 0 } note ? $"{s.Text} — {note}" : s.Text, 12.5, s.Status == StepStatus.Next ? NativeLook.TextSecondary : NativeLook.TextPrimary);
            text.TextTrimming = TextTrimming.CharacterEllipsis;
            Grid.SetColumn(text, 1);
            row.Children.Add(text);
            if (s.Status == StepStatus.Running)
            {
                var ring = new ProgressRing { IsActive = true, Width = 12, Height = 12, MinWidth = 12, MinHeight = 12 };
                Grid.SetColumn(ring, 2);
                row.Children.Add(ring);
            }
            AutomationProperties.SetAutomationId(row, $"answer-card-step-{++n}");
            AutomationProperties.SetName(row, $"{s.Verb} {s.Text}");
            list.Children.Add(row);
        }
        return list;
    }

    private FrameworkElement Approval(CardApprovalBox box, ElementTheme theme)
    {
        var inner = new StackPanel { Spacing = 4 };
        var q = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 6 };
        q.Children.Add(Theme.Icon(NativeLook.Glyph.Warning, theme, NativeLook.Caution, 13));
        var question = Text(box.Question, 13, NativeLook.TextPrimary, FontWeights.SemiBold);
        question.FontFamily = new FontFamily("Cascadia Mono, Consolas");
        question.TextWrapping = TextWrapping.Wrap;
        question.MaxWidth = CardWidth - 90;
        q.Children.Add(question);
        inner.Children.Add(q);
        inner.Children.Add(Text(box.RiskLine, 12, NativeLook.TextSecondary));
        if (box.Context is { Length: > 0 } ctx) inner.Children.Add(Text(ctx, 12, NativeLook.TextSecondary));
        var buttons = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        if (!box.Answered)
        {
            buttons.Children.Add(CardChrome.KeyCapButton(theme, "Yes", "Enter", () => ActionInvoked?.Invoke(Generation, "approve"), "answer-card-approve"));
            buttons.Children.Add(CardChrome.KeyCapButton(theme, "No", "Esc", () => ActionInvoked?.Invoke(Generation, "deny"), "answer-card-deny"));
            buttons.Children.Add(Text("or say “yes” / “no”", 12, NativeLook.TextTertiary));
        }
        else
        {
            buttons.Children.Add(Text("answered — waiting for the desk…", 12, NativeLook.TextTertiary));
        }
        inner.Children.Add(buttons);
        if (box.Line is { Length: > 0 } line) inner.Children.Add(Text(line, 12, NativeLook.AccentText));
        var border = new Border
        {
            Child = inner,
            Padding = new Thickness(10, 8, 10, 8),
            CornerRadius = CardChrome.OverlayRadius,
            BorderThickness = new Thickness(1),
            BorderBrush = Theme.Brush(NativeLook.Caution, theme),
            Background = Theme.Brush(NativeLook.ControlFill, theme),
        };
        AutomationProperties.SetAutomationId(border, "answer-card-approval");
        AutomationProperties.SetName(border, $"{box.Question} {box.RiskLine}");
        return border;
    }

    private FrameworkElement Chips(AnswerCardContent c, ElementTheme theme)
    {
        var row = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 4 };
        int n = 0;
        foreach (var chip in c.Chips.TakeLast(6))
        {
            var b = new Border
            {
                CornerRadius = CardChrome.ControlRadius,
                Padding = new Thickness(6, 1, 6, 2),
                BorderThickness = new Thickness(1),
                BorderBrush = Theme.Brush(chip.Running ? NativeLook.Accent : chip.Failed ? NativeLook.Critical : NativeLook.ControlStroke, theme),
                Background = Theme.Brush(NativeLook.ControlFill, theme),
                Child = Text(chip.Name, 11.5, chip.Running ? NativeLook.AccentText : NativeLook.TextSecondary),
            };
            AutomationProperties.SetAutomationId(b, $"answer-card-chip-{++n}");
            AutomationProperties.SetName(b, chip.Name);
            if (c.OpenUrl is { } url) b.Tapped += (_, _) => _ = Links.Open(new Uri(url));
            row.Children.Add(b);
        }
        if (c.Chips.Count > 6) row.Children.Add(Text($"+{c.Chips.Count - 6}", 11.5, NativeLook.TextTertiary));
        return new ScrollViewer { Content = row, HorizontalScrollBarVisibility = ScrollBarVisibility.Hidden, VerticalScrollBarVisibility = ScrollBarVisibility.Disabled, HorizontalScrollMode = ScrollMode.Enabled };
    }

    private FrameworkElement Status(AnswerCardContent c, ElementTheme theme)
    {
        var row = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 6 };
        // 192w P3: while the reasoning text is on screen it is the sign of life — no bare spinner next to it.
        if (c.Busy && c.Thinking is not { Active: true }) row.Children.Add(new ProgressRing { IsActive = true, Width = 12, Height = 12, MinWidth = 12, MinHeight = 12 });
        string key = c.Tone switch
        {
            CardTone.Failed => NativeLook.Critical,
            CardTone.Caution => NativeLook.Caution,
            CardTone.Success => NativeLook.Success,
            CardTone.Working => NativeLook.AccentText,
            _ => NativeLook.TextSecondary,
        };
        var t = Text(c.Status, 12, key);
        t.TextWrapping = TextWrapping.Wrap;
        t.MaxWidth = CardWidth - 50;
        AutomationProperties.SetAutomationId(t, "answer-card-status");
        row.Children.Add(t);
        return row;
    }

    private FrameworkElement ActionsRow(AnswerCardContent c, ElementTheme theme)
    {
        var row = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        foreach (var a in c.Actions)
        {
            Button b;
            if (a.Cap is { Length: > 0 } cap) b = CardChrome.KeyCapButton(theme, a.Label, cap, () => ActionInvoked?.Invoke(Generation, a.Id), $"answer-card-action-{a.Id}");
            else
            {
                b = new Button { Content = a.Label, FontSize = 12, Padding = new Thickness(10, 3, 10, 4) };
                if (a.Primary && Application.Current?.Resources.TryGetValue("AccentButtonStyle", out var st) == true && st is Style style) b.Style = style;
                b.Click += (_, _) => ActionInvoked?.Invoke(Generation, a.Id);
                AutomationProperties.SetAutomationId(b, $"answer-card-action-{a.Id}");
            }
            row.Children.Add(b);
        }
        return row;
    }

    private static TextBlock Text(string s, double size, string key, global::Windows.UI.Text.FontWeight? weight = null)
    {
        var t = new TextBlock { Text = s, FontSize = size, TextTrimming = TextTrimming.CharacterEllipsis, VerticalAlignment = VerticalAlignment.Center };
        t.Foreground = Theme.Brush(key, ElementTheme.Default);
        if (weight is { } w) t.FontWeight = w;
        return t;
    }

    /// <summary>≤ 70 % of the display's visible height, minus the chrome around the body (DIPs).</summary>
    private double MaxBodyHeight()
    {
        var m = anchor ?? ScreenMonitor.At(ScreenMonitor.All(), 0, 0);
        double visible = m.WorkArea.Height / Math.Max(0.5, m.Scale);
        return visible * MaxScreenShare - 170;
    }

    /// <summary>Top centre of the anchored display's work area (the island area, <see cref="IslandModel.DefaultFrame"/>), sized to the content.</summary>
    private void Place()
    {
        var m = anchor ?? ScreenMonitor.At(ScreenMonitor.All(), 0, 0);
        double scale = Math.Max(0.5, m.Scale);
        shell.Measure(new global::Windows.Foundation.Size(CardWidth, double.PositiveInfinity));
        double maxH = m.WorkArea.Height / scale * MaxScreenShare;
        double h = Math.Clamp(shell.DesiredSize.Height + 2, 60, Math.Max(60, maxH));
        int cw = (int)Math.Round(CardWidth * scale), ch = (int)Math.Round(h * scale); // the client the content measured for
        var f = IslandModel.DefaultFrame(m.AsIslandDisplay(), (cw + ncW, ch + ncH));
        int y = f.Y;
        if (AvoidRect?.Invoke() is { } isl && isl.X < f.X + f.Width && f.X < isl.X + isl.Width && isl.Y < y + f.Height && y < isl.Y + isl.Height)
        {
            y = isl.Y + isl.Height + (int)Math.Round(8 * scale); // below the shown island (the Mac's pillFrame rule)
        }
        Place(new RectInt32(f.X, y, f.Width, f.Height));
        // The window rect is not all client: the DWM edge of the frameless window takes a few px (the R1 renders were 544 px wide for
        // 550 asked, and the bottom caps clipped). Learn the deficit from ClientSize once and grow the window by it, centred.
        var client = AppWindow.ClientSize;
        int dw = cw - client.Width, dh = ch - client.Height;
        if (client.Width > 0 && client.Height > 0 && (dw > 0 || dh > 0) && dw < 48 && dh < 48)
        {
            dw = Math.Max(0, dw);
            dh = Math.Max(0, dh);
            ncW += dw;
            ncH += dh;
            Log.Write($"answer-card: client deficit {dw}×{dh} px — the window now asks {ncW}×{ncH} px over the content");
            Place(new RectInt32(f.X - dw / 2, y, f.Width + dw, f.Height + dh));
        }
    }
}

/// <summary>A XAML element rendered to a PNG file (RenderTargetBitmap → BitmapEncoder), for the 153 probes' evidence.</summary>
internal static class XamlPng
{
    public static async Task Write(UIElement element, string path)
    {
        var rtb = new Microsoft.UI.Xaml.Media.Imaging.RenderTargetBitmap();
        await rtb.RenderAsync(element);
        var pixels = await rtb.GetPixelsAsync();
        var bytes = System.Runtime.InteropServices.WindowsRuntime.WindowsRuntimeBufferExtensions.ToArray(pixels);
        if (Path.GetDirectoryName(path) is { Length: > 0 } dir) Directory.CreateDirectory(dir);
        using var stream = new global::Windows.Storage.Streams.InMemoryRandomAccessStream();
        var encoder = await global::Windows.Graphics.Imaging.BitmapEncoder.CreateAsync(global::Windows.Graphics.Imaging.BitmapEncoder.PngEncoderId, stream);
        encoder.SetPixelData(global::Windows.Graphics.Imaging.BitmapPixelFormat.Bgra8, global::Windows.Graphics.Imaging.BitmapAlphaMode.Premultiplied,
            (uint)rtb.PixelWidth, (uint)rtb.PixelHeight, 96, 96, bytes);
        await encoder.FlushAsync();
        stream.Seek(0);
        using var file = File.Create(path);
        await stream.AsStreamForRead().CopyToAsync(file);
    }
}