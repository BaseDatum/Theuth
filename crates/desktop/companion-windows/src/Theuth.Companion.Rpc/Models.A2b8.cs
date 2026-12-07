using System.Text.Json.Serialization;

namespace Theuth.Companion.Rpc;

/// <summary><c>list_project_styles</c> row (<c>agent::ProjectStyle</c>): a project's Lucide icon name and mineral colour key; both optional.</summary>
public sealed record ProjectStyle
{
    [JsonRequired] public string Name { get; init; } = "";
    public string? Icon { get; init; }
    public string? Color { get; init; }
}