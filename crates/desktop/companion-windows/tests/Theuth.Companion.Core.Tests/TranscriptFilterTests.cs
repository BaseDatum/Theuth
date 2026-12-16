using System.Text;
using Theuth.Companion.Core;
using Theuth.Companion.Rpc;
using Xunit;

namespace Theuth.Companion.Core.Tests;

/// <summary>Lane 1: tests for the ported TranscriptFilter classifier, chip extraction, tool summaries, and structured cards.</summary>
public sealed class TranscriptFilterTests
{
    private static TranscriptEntry Decode(string json) =>
        TheuthJson.Deserialize<TranscriptEntry>(Encoding.UTF8.GetBytes(json));

    [Fact]
    public void TranscriptFilter_PlainUserAndAssistantRows()
    {
        var entries = new[]
        {
            new TranscriptEntry { Role = "user", Text = "Hello **world**" },
            new TranscriptEntry { Role = "assistant", Text = "Hi there!" },
            new TranscriptEntry { Role = "assistant", Text = "   " },
        };
        var rows = TranscriptFilter.Rows(entries);
        Assert.Equal(2, rows.Count);
        var u = Assert.IsType<TranscriptRow.User>(rows[0]);
        Assert.Equal("Hello **world**", u.Text);
        Assert.Empty(u.Chips);
        var a = Assert.IsType<TranscriptRow.Assistant>(rows[1]);
        Assert.Equal("Hi there!", a.Text);
    }

    [Fact]
    public void TranscriptFilter_HidesInternalTagsAndRemovedEntries()
    {
        var entries = new[]
        {
            new TranscriptEntry { Role = "user", Text = "<context_summary>hidden</context_summary>" },
            new TranscriptEntry { Role = "user", Text = "<runtime>os=windows</runtime>" },
            new TranscriptEntry { Role = "user", Text = "deleted", Context = new HistoryContext { Removed = true } },
            new TranscriptEntry { Role = "user", Text = "<nudge>keep going</nudge>" },
            new TranscriptEntry { Role = "user", Text = "Visible message" },
        };
        var rows = TranscriptFilter.Rows(entries, showNudges: false);
        var only = Assert.Single(rows);
        Assert.Equal("Visible message", Assert.IsType<TranscriptRow.User>(only).Text);

        var withNudges = TranscriptFilter.Rows(entries, showNudges: true);
        Assert.Equal(2, withNudges.Count);
        var card = Assert.IsType<TranscriptRow.Card>(withNudges[0]);
        Assert.Equal(TranscriptCardKind.EngineNotice, card.Kind);
        Assert.Equal("Nudge", card.Title);
    }

    [Fact]
    public void TranscriptFilter_ExtractsUserChipsAndChannelOrigin()
    {
        var entries = new[]
        {
            new TranscriptEntry
            {
                Role = "user",
                Text = "<skill name=\"rust-debug\">...</skill>\n[attached note n1 \"Design doc\"]\nPlease inspect this",
                Channel = new HistoryChannel { Via = "telegram", Chat = "dm", From = "Alex" },
            },
        };
        var rows = TranscriptFilter.Rows(entries);
        var user = Assert.IsType<TranscriptRow.User>(Assert.Single(rows));
        Assert.Equal("Please inspect this", user.Text);
        Assert.Contains(user.Chips, c => c.Kind == TranscriptChipKind.Channel && c.Label.Contains("Telegram", StringComparison.OrdinalIgnoreCase));
        Assert.Contains(user.Chips, c => c.Kind == TranscriptChipKind.Skill && c.Label == "rust-debug");
        Assert.Contains(user.Chips, c => c.Kind == TranscriptChipKind.Attachment && c.Label == "Design doc");
    }

    [Fact]
    public void TranscriptFilter_ToolSummaryUsesPriorityArgsAndTruncates()
    {
        var args = TheuthJson.Deserialize<JsonValue>(Encoding.UTF8.GetBytes("{\"command\":\"git status --short --branch\"}"));
        Assert.Equal("\u25B8 shell  git status --short --branch", TranscriptFilter.ToolSummary("shell", args));

        var longCmd = new string('x', 80);
        var longArgs = TheuthJson.Deserialize<JsonValue>(Encoding.UTF8.GetBytes($"{{\"path\":\"{longCmd}\"}}"));
        var summary = TranscriptFilter.ToolSummary("read_file", longArgs);
        Assert.StartsWith("\u25B8 read_file  ", summary);
        Assert.EndsWith("\u2026", summary);
        Assert.True(summary.Length <= "\u25B8 read_file  ".Length + 64);

        var toolEntry = Decode("{\"role\":\"tool\",\"name\":\"shell\",\"args\":{\"command\":\"ls\"},\"result\":[\"err\",true]}");
        var row = Assert.IsType<TranscriptRow.Tool>(Assert.Single(TranscriptFilter.Rows(new[] { toolEntry })));
        Assert.Equal("shell", row.Name);
        Assert.Equal("\u25B8 shell  ls", row.Summary);
        Assert.True(row.IsError);
    }

    [Fact]
    public void TranscriptFilter_ClassifiesStructuredCards()
    {
        var entries = new[]
        {
            new TranscriptEntry { Role = "user", Text = "<subagent_result name=\"reviewer\" status=\"done\">All tests pass.</subagent_result>" },
            new TranscriptEntry { Role = "user", Text = "<message from=\"worker-1\">Ready for merge</message>" },
            new TranscriptEntry { Role = "user", Text = "<schedule name=\"nightly\">Build green</schedule>" },
            new TranscriptEntry { Role = "user", Text = "<reminder id=\"r1\">Check deploy</reminder>" },
            new TranscriptEntry { Role = "user", Text = "<advisory severity=\"high\">Disk almost full</advisory>" },
            new TranscriptEntry { Role = "user", Text = "<engine_restart at=\"12:00:00\" kind=\"upgrade\"/>" },
            new TranscriptEntry { Role = "user", Text = "[broadcast ab12 \u00B7 3 sessions]\nDeploy starting in 5m" },
            new TranscriptEntry { Role = "user", Text = "Wake: task t1 \u2014 Fix bug. Reason: assigned. Do not switch to another task until this wake is handled." },
        };
        var rows = TranscriptFilter.Rows(entries);
        Assert.Equal(8, rows.Count);
        Assert.Equal(TranscriptCardKind.Subagent, Assert.IsType<TranscriptRow.Card>(rows[0]).Kind);
        Assert.Equal(TranscriptCardKind.Peer, Assert.IsType<TranscriptRow.Card>(rows[1]).Kind);
        Assert.Equal(TranscriptCardKind.Schedule, Assert.IsType<TranscriptRow.Card>(rows[2]).Kind);
        Assert.Equal(TranscriptCardKind.Reminder, Assert.IsType<TranscriptRow.Card>(rows[3]).Kind);
        Assert.Equal(TranscriptCardKind.Advisory, Assert.IsType<TranscriptRow.Card>(rows[4]).Kind);
        Assert.Equal(TranscriptCardKind.EngineRestart, Assert.IsType<TranscriptRow.Card>(rows[5]).Kind);
        Assert.Equal(TranscriptCardKind.Broadcast, Assert.IsType<TranscriptRow.Card>(rows[6]).Kind);
        Assert.Equal(TranscriptCardKind.Wake, Assert.IsType<TranscriptRow.Card>(rows[7]).Kind);
    }

    [Fact]
    public void TranscriptFilter_ClassifiesInfoErrorAndWireRoles()
    {
        var entries = new[]
        {
            Decode("{\"role\":\"error\",\"text\":\"RPC timeout\"}"),
            Decode("{\"role\":\"compacted\",\"summary\":\"Summarised 12 turns\"}"),
            Decode("{\"role\":\"interrupted\",\"text\":\"reconnecting\"}"),
            Decode("{\"role\":\"advisory\",\"advisory\":{\"notes\":[{\"severity\":\"high\",\"note\":\"Watch disk\"}]}}"),
            Decode("{\"role\":\"moved\",\"moved\":{\"to\":\"laptop\",\"from\":\"desktop\"}}"),
        };
        var rows = TranscriptFilter.Rows(entries);
        Assert.Equal(5, rows.Count);
        Assert.Equal("RPC timeout", Assert.IsType<TranscriptRow.Error>(rows[0]).Text);
        Assert.IsType<TranscriptRow.Info>(rows[1]);
        Assert.IsType<TranscriptRow.Info>(rows[2]);
        Assert.Equal(TranscriptCardKind.Advisory, Assert.IsType<TranscriptRow.Card>(rows[3]).Kind);
        Assert.Equal(TranscriptCardKind.Moved, Assert.IsType<TranscriptRow.Card>(rows[4]).Kind);
    }
}
