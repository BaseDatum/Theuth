using Theuth.Companion.Rpc;
using Xunit;

namespace Theuth.Companion.Rpc.Tests;

/// <summary>01a24f13-a2b8 stage 2: <c>broadcast</c> and <c>create_session</c> against the loopback engine, and <c>finished_at</c> on a session row.</summary>
[Collection("loopback engine")]
public sealed class RpcClientPanelTests
{
    private static Task<T> B<T>(Task<T> t) => t.WaitAsync(FakeEngine.Bound);

    [Fact]
    public async Task BroadcastCallsTheMethodAndCountsStartedAndQueuedRows()
    {
        await using var engine = await FakeEngine.StartAsync();
        engine.Respond = r => r.GetProperty("method").GetString() == "broadcast"
            ? FakeEngine.Reply(r, """{"id":"b1","at":"2026-12-07T09:00:00Z","rows":[{"session":"a","title":"A","parent":null,"outcome":{"outcome":"started"}},{"session":"b","title":"B","outcome":{"outcome":"queued","input_id":"i","delivery":"steer"}},{"session":"c","title":"C","outcome":{"outcome":"skipped","reason":"remote node"}}]}""")
            : FakeEngine.DefaultRespond(r);
        var rec = new Recorder();
        await using var client = new RpcClient(new EngineLocation(engine.Url, "t"), rec.OnState, rec.OnEvent);
        client.Start();
        await rec.WaitOpenCountAsync(1);

        var receipt = await B(client.BroadcastAsync("running", null, "hello"));

        Assert.Single(engine.RequestsFor("broadcast"));
        Assert.Equal(3, receipt.Rows.Count);
        Assert.Equal(2, receipt.SentCount);
    }

    [Fact]
    public async Task CreateSessionDecodesTheOpenedSession()
    {
        await using var engine = await FakeEngine.StartAsync();
        engine.Respond = r => r.GetProperty("method").GetString() == "create_session"
            ? FakeEngine.Reply(r, """{"session":"s1","root":"s1","storage":"durable"}""")
            : FakeEngine.DefaultRespond(r);
        var rec = new Recorder();
        await using var client = new RpcClient(new EngineLocation(engine.Url, "t"), rec.OnState, rec.OnEvent);
        client.Start();
        await rec.WaitOpenCountAsync(1);

        var open = await B(client.CreateSessionAsync("Theuth"));

        Assert.Single(engine.RequestsFor("create_session"));
        Assert.Equal(("s1", "s1"), (open.Session, open.Root));
    }
}
