namespace Theuth.Companion.Rpc.Tests;

/// <summary>01a24f13-a2b8: <c>list_project_styles</c> — the capsule rail's project icon and colour — against the loopback engine.</summary>
[Collection("loopback engine")]
public sealed class RpcClientA2b8Tests
{
    private static Task<T> B<T>(Task<T> t) => t.WaitAsync(FakeEngine.Bound);

    [Fact]
    public async Task ListProjectStylesCallsTheMethodWithNoParamsAndDecodesTheRows()
    {
        await using var engine = await FakeEngine.StartAsync();
        engine.Respond = r => r.GetProperty("method").GetString() == "list_project_styles"
            ? FakeEngine.Reply(r, """[{"name":"Theuth","icon":"Rocket","color":"carnelian"},{"name":"Home","icon":null,"color":null}]""")
            : FakeEngine.DefaultRespond(r);
        var rec = new Recorder();
        await using var client = new RpcClient(new EngineLocation(engine.Url, "t"), rec.OnState, rec.OnEvent);
        client.Start();
        await rec.WaitOpenCountAsync(1);

        var styles = await B(client.ListProjectStylesAsync());

        Assert.Single(engine.RequestsFor("list_project_styles"));
        Assert.Equal(2, styles.Count);
        Assert.Equal(("Theuth", "Rocket", "carnelian"), (styles[0].Name, styles[0].Icon, styles[0].Color));
        Assert.Equal(("Home", null, null), (styles[1].Name, styles[1].Icon, styles[1].Color));
    }
}
