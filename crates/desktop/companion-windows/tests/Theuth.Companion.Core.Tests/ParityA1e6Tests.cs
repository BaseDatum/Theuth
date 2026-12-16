namespace Theuth.Companion.Core.Tests;

// 01a24f13-a1e6: six Mac-parity fixes whose decisions are pure (tray menu rows and accelerators, the rail's disconnected dot,
// the hub name, the status count text, the Inbox's oldest-first focus).

public sealed class TrayMenuParityTests
{
    private static readonly DateTimeOffset Now = new(2026, 12, 7, 6, 0, 0, TimeSpan.Zero);

    private static IReadOnlyList<TrayEntry> Menu(bool login = false, bool canLogin = true, bool canPause = true) =>
        TrayMenuModel.Build(new TrayMenuState(login, canLogin, canPause, null, Now, Now.AddDays(1)));

    [Fact]
    public void TrayMenu_HasAgentsRow()
    {
        var m = Menu();
        var agents = Assert.Single(m, e => e.Command == TrayCommand.Agents);
        Assert.Equal("Agents…", agents.Title);
        Assert.True(agents.Enabled);
        Assert.Null(agents.Accel); // the Mac row has no key equivalent and no global hotkey
        // Mac: inserted at index 2 — straight after "Ask theuth…".
        Assert.Equal(new[] { TrayCommand.OpenTheuth, TrayCommand.Ask, TrayCommand.Agents }, m.Take(3).Select(e => e.Command!.Value));
    }

    [Fact]
    public void TrayMenu_MirrorsMacStatusMenuItems()
    {
        var titles = Menu().Where(e => !e.IsSeparator).Select(e => e.Title).ToArray();
        Assert.Equal(new[]
        {
            "Open theuth", "Ask theuth…", "Agents…", "Pause notifications", "Launch at login",
            "Keyboard shortcuts…", "Settings…", "Quit theuth", "Quit theuth Companion",
        }, titles);
    }

    [Fact]
    public void TrayMenu_AcceleratorsAreTheMacChordsWithCtrlForCmd()
    {
        var m = Menu();
        TrayAccel A(TrayCommand c) => m.Single(e => e.Command == c).Accel!;
        Assert.Equal(("/", VirtualKeys.Oem2Slash, "Ctrl+/"), (A(TrayCommand.Shortcuts).Key, A(TrayCommand.Shortcuts).Vk, A(TrayCommand.Shortcuts).Text)); // ⌘/
        Assert.Equal((",", VirtualKeys.OemComma, "Ctrl+,"), (A(TrayCommand.Settings).Key, A(TrayCommand.Settings).Vk, A(TrayCommand.Settings).Text)); // ⌘,
        Assert.Equal(("Q", (ushort)'Q', "Ctrl+Q"), (A(TrayCommand.QuitTheuth).Key, A(TrayCommand.QuitTheuth).Vk, A(TrayCommand.QuitTheuth).Text)); // ⌘Q
        Assert.Null(m.Single(e => e.Command == TrayCommand.QuitCompanion).Accel); // Mac: "Quit theuth Companion" has none
        // Shown as shortcut text: the title and the chord are tab-separated, the way Win32 menus right-align an accelerator.
        Assert.Equal("Keyboard shortcuts…\tCtrl+/", m.Single(e => e.Command == TrayCommand.Shortcuts).Label);
        Assert.Equal("Quit theuth\tCtrl+Q", m.Single(e => e.Command == TrayCommand.QuitTheuth).Label);
        Assert.Equal("Agents…", m.Single(e => e.Command == TrayCommand.Agents).Label);
    }

    [Fact]
    public void TrayMenu_AcceleratorLookupNeedsCtrlAndAnEnabledRow()
    {
        var m = Menu();
        Assert.Equal(TrayCommand.Shortcuts, TrayMenuModel.FindAccelerator(m, VirtualKeys.Oem2Slash, ctrl: true));
        Assert.Equal(TrayCommand.Settings, TrayMenuModel.FindAccelerator(m, VirtualKeys.OemComma, ctrl: true));
        Assert.Equal(TrayCommand.QuitTheuth, TrayMenuModel.FindAccelerator(m, 'Q', ctrl: true));
        Assert.Null(TrayMenuModel.FindAccelerator(m, 'Q', ctrl: false)); // a bare Q is a mnemonic's business, not a chord
        Assert.Null(TrayMenuModel.FindAccelerator(m, 'W', ctrl: true));
        var off = m.Select(e => e.Command == TrayCommand.Shortcuts ? e with { Enabled = false } : e).ToList();
        Assert.Null(TrayMenuModel.FindAccelerator(off, VirtualKeys.Oem2Slash, ctrl: true));
    }

    [Fact]
    public void TrayMenu_AcceleratorDelegationHonoursSubmenusAndSyntheticCommandIds()
    {
        // Matches how TrayMenu.cs constructs TrayEntry nodes with synthetic Win32 command IDs and delegates chord lookup to FindAccelerator.
        var entries = new TrayEntry[]
        {
            new(null, "Pause", Enabled: true, Sub: new TrayEntry[]
            {
                new((TrayCommand)101, "Pause 1h", Enabled: true, Accel: new TrayAccel("P", 'P')),
            }),
            new(null, "DisabledSub", Enabled: false, Sub: new TrayEntry[]
            {
                new((TrayCommand)102, "Inner", Enabled: true, Accel: new TrayAccel("X", 'X')),
            }),
            TrayEntry.Separator,
            new((TrayCommand)201, "Settings…", Enabled: true, Accel: new TrayAccel("", VirtualKeys.OemComma)),
            new(null, "NoAction", Enabled: true, Accel: new TrayAccel("", 'N')),
        };
        Assert.Equal((TrayCommand)101, TrayMenuModel.FindAccelerator(entries, 'P', ctrl: true));
        Assert.Null(TrayMenuModel.FindAccelerator(entries, 'P', ctrl: false));
        Assert.Null(TrayMenuModel.FindAccelerator(entries, 'X', ctrl: true)); // disabled parent submenu blocks inner chord
        Assert.Equal((TrayCommand)201, TrayMenuModel.FindAccelerator(entries, VirtualKeys.OemComma, ctrl: true));
        Assert.Null(TrayMenuModel.FindAccelerator(entries, 'N', ctrl: true)); // no action/command bound
    }

    [Fact]
    public void TrayMenu_DelegatesAcceleratorsToTrayMenuModelWithoutPrivateMap()
    {
        var src = ReadAppSource("Windows", "TrayMenu.cs");
        Assert.Contains("TrayMenuModel.FindAccelerator(", src);
        Assert.DoesNotContain("Dictionary<ushort, uint>", src);
        Assert.DoesNotContain("accels", src);
    }

    internal static string ReadAppSource(string folder, string file)
    {
        var d = new DirectoryInfo(AppContext.BaseDirectory);
        while (d is not null)
        {
            var p = Path.Combine(d.FullName, "src", "Theuth.Companion", folder, file);
            if (File.Exists(p)) return File.ReadAllText(p);
            d = d.Parent;
        }
        throw new FileNotFoundException($"Could not locate src/Theuth.Companion/{folder}/{file}");
    }

    [Fact]
    public void TrayMenu_PauseAndLoginRowsKeepTheirStates()
    {
        var m = Menu(login: true, canLogin: false, canPause: false);
        Assert.False(m.Single(e => e.Command == TrayCommand.Pause).Enabled);
        var login = m.Single(e => e.Command == TrayCommand.LaunchAtLogin);
        Assert.False(login.Enabled);
        Assert.True(login.Checked);
        var on = Menu(login: false);
        Assert.True(on.Single(e => e.Command == TrayCommand.Pause).Enabled);
        Assert.False(on.Single(e => e.Command == TrayCommand.LaunchAtLogin).Checked);
        // Paused: the row says until when (PauseMenu.Title) and the submenu carries the check.
        var paused = TrayMenuModel.Build(new TrayMenuState(false, true, true, Now.AddMinutes(30), Now, Now.AddDays(1)));
        var row = paused.Single(e => e.Command == TrayCommand.Pause);
        Assert.StartsWith("Pause notifications (until ", row.Title);
        Assert.Equal(new[] { TrayCommand.PauseHour, TrayCommand.PauseTomorrow, TrayCommand.PauseOff }, row.Sub!.Select(e => e.Command!.Value));
        Assert.Equal(new[] { true, false, false }, row.Sub!.Select(e => e.Checked));
        Assert.Equal(new[] { false, false, true }, Menu().Single(e => e.Command == TrayCommand.Pause).Sub!.Select(e => e.Checked));
    }
}

public sealed class RailSettingsDotTests
{
    [Theory]
    [InlineData(RpcClient.State.Connecting)]
    [InlineData(RpcClient.State.Reconnecting)]
    [InlineData(RpcClient.State.Closed)]
    public void RailSettingsDot_ShowsWhenDisconnected(RpcClient.State s) => Assert.True(RailStatus.SettingsDotVisible(s));

    [Fact]
    public void RailSettingsDot_HiddenWhenConnected() => Assert.False(RailStatus.SettingsDotVisible(RpcClient.State.Open));
}

public sealed class HubNameTests
{
    [Fact]
    public void HubName_FallsBackWhenUnknown()
    {
        Assert.Equal("—", EngineInfo.HubName(null)); // no mesh_status yet (Mac: store.meshStatus?.hubName ?? "—")
        var noLease = new MeshStatus { SelfId = "a", SelfName = "mbp", Peers = new(), LeaseInfo = new() { Holder = null } };
        Assert.Equal("—", EngineInfo.HubName(noLease)); // nobody holds the lease
    }

    [Fact]
    public void HubName_IsTheLeaseHoldersName()
    {
        var self = new MeshStatus { SelfId = "a", SelfName = "p50", Peers = new(), LeaseInfo = new() { Holder = "a" } };
        Assert.Equal("p50", EngineInfo.HubName(self));
        var peer = new MeshStatus
        {
            SelfId = "a", SelfName = "p50", LeaseInfo = new() { Holder = "b" },
            Peers = new(new[] { new MeshStatus.Peer { Id = "b", Name = "mbp", Reachable = true } }),
        };
        Assert.Equal("mbp", EngineInfo.HubName(peer));
        Assert.NotEqual("— (Ask bar wave)", EngineInfo.HubName(self)); // the hard-coded string is gone
    }

    [Fact]
    public async Task EnginePageModel_UpdatesHubRowImmediatelyWhenMeshStatusArrives()
    {
        Assert.True(EngineInfo.ShouldRefreshOnStoreProperty(nameof(StoreModel.Connection)));
        Assert.True(EngineInfo.ShouldRefreshOnStoreProperty(nameof(StoreModel.Mesh)));
        Assert.False(EngineInfo.ShouldRefreshOnStoreProperty(nameof(StoreModel.Items)));

        var clock = new ManualScheduler();
        var engine = new Engine149
        {
            Mesh = new MeshStatus
            {
                SelfId = "eng-a",
                SelfName = "p50",
                LeaseInfo = new MeshStatus.Lease { Holder = "eng-b" },
                Peers = ValueList.Of(new MeshStatus.Peer { Id = "eng-b", Name = "mbp", Reachable = true }),
            },
        };
        var store = new StoreModel(engine, clock, () => clock.Now);
        using var page = new EnginePageModel(store);
        int refreshes = 0;
        page.Changed += () => refreshes++;

        Assert.Equal("—", page.Hub);
        Assert.Equal("connecting", page.Connection);

        // Connection state updates immediately.
        store.HandleState(RpcClient.State.Open);
        Assert.Equal("open", page.Connection);
        Assert.Equal(1, refreshes);

        // Mesh status arriving refreshes the Hub row immediately (no 2 s poll wait).
        await store.Refetch149Async();
        Assert.Equal("mbp", page.Hub);
        Assert.Equal(2, refreshes);

        // Lease moves to self: Hub updates immediately again.
        engine.Mesh = engine.Mesh with { LeaseInfo = new MeshStatus.Lease { Holder = "eng-a" } };
        await store.Refetch149Async();
        Assert.Equal("p50", page.Hub);
        Assert.Equal(3, refreshes);

        // Verify SettingsWindow.cs wires Store.Mesh, CaptureAffinityGate, and ImmersiveDark.
        var src = TrayMenuParityTests.ReadAppSource("Settings", "SettingsWindow.cs");
        Assert.Contains("nameof(Store.Mesh)", src);
        Assert.Contains("CaptureAffinityGate", src);
        Assert.Contains("WDA_EXCLUDEFROMCAPTURE", src);
        Assert.Contains("FrameworkBackdrop.ImmersiveDark", src);
    }
}

public sealed class StatusCountTextTests
{
    [Fact]
    public void StatusCountText_ZeroIsEmptyAndNothingNeedsYou()
    {
        Assert.Equal("", TrayStatus.CountText(0));
        Assert.Equal("nothing needs you", TrayStatus.AccessibleValue(0));
        Assert.Equal("theuth · nothing needs you", TrayStatus.Tooltip(0));
        Assert.Equal("", TrayStatus.CountText(-3)); // never negative
    }

    [Fact]
    public void StatusCountText_ShowsTheExactCountAndNeedYouValue()
    {
        Assert.Equal("1", TrayStatus.CountText(1));
        Assert.Equal("51", TrayStatus.CountText(51)); // Mac prints the number; only the icon sprite saturates at 9+
        Assert.Equal("1 needs you", TrayStatus.AccessibleValue(1));
        Assert.Equal("3 need you", TrayStatus.AccessibleValue(3));
        Assert.Equal("51 need you", TrayStatus.AccessibleValue(51));
        Assert.Equal("theuth · 51 need you", TrayStatus.Tooltip(51));
    }

    [Theory]
    [InlineData(0, "0")]
    [InlineData(1, "1")]
    [InlineData(9, "9")]
    [InlineData(10, "9plus")]
    [InlineData(51, "9plus")]
    public void StatusCountText_SpriteKeyFollowsTheTraySprites(int n, string key) => Assert.Equal(key, TrayStatus.SpriteKey(n));
}

public sealed class InboxFocusTests
{
    private static AttentionItem Item(string id, AttentionKind kind, ulong since) => new() { Id = id, Kind = kind, Title = id, AtMs = since, WaitingSinceMs = since };

    [Fact]
    public void InboxFocus_PicksOldestNeedsYou()
    {
        // Deliberately not in panel order: a newer needs-you first, an even older finished one, the oldest needs-you last.
        var items = new[]
        {
            Item("new", AttentionKind.Approval, 3_000),
            Item("done", AttentionKind.Finished, 100),
            Item("receipt", AttentionKind.Show, 50),
            Item("old", AttentionKind.Review, 1_000),
            Item("mid", AttentionKind.Blocked, 2_000),
        };
        Assert.Equal("old", InboxFocus.OldestNeedsYou(items)!.Id);
    }

    [Fact]
    public void InboxFocus_TiesBreakByIdAndNothingWaitingIsNull()
    {
        var tie = new[] { Item("b", AttentionKind.Approval, 5), Item("a", AttentionKind.Decision, 5) };
        Assert.Equal("a", InboxFocus.OldestNeedsYou(tie)!.Id);
        Assert.Null(InboxFocus.OldestNeedsYou(new[] { Item("f", AttentionKind.Finished, 1) }));
        Assert.Null(InboxFocus.OldestNeedsYou(Array.Empty<AttentionItem>()));
    }
}
