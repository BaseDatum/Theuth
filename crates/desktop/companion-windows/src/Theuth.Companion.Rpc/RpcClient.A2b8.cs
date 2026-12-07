namespace Theuth.Companion.Rpc;

/// <summary>01a24f13-a2b8: the one call the single-capsule rail adds (api.rs <c>list_project_styles</c>): each project's icon and colour.</summary>
public sealed partial class RpcClient
{
    /// <summary><c>list_project_styles()</c>: <see cref="ProjectStyle"/> rows (the Mac's <c>client.listProjectStyles()</c>).</summary>
    public Task<ValueList<ProjectStyle>> ListProjectStylesAsync() => CallAsync<ValueList<ProjectStyle>>("list_project_styles");
}
