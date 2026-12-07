namespace Theuth.Companion.Core;

/// <summary>The status item's count and its accessible value (Swift <c>AppDelegate.updateStatusItem</c>).</summary>
public static class TrayStatus
{
    /// <summary>The visible count: the exact number, or nothing at zero.</summary>
    public static string CountText(int needsYou) => needsYou > 0 ? needsYou.ToString(System.Globalization.CultureInfo.InvariantCulture) : "";

    /// <summary>Mac: "N need you" / "nothing needs you". Windows keeps the singular "1 needs you" the rail already says.</summary>
    public static string AccessibleValue(int needsYou) => needsYou <= 0 ? "nothing needs you" : needsYou == 1 ? "1 needs you" : $"{needsYou} need you";

    /// <summary>The tray tooltip, which is also the icon's accessible name on Windows.</summary>
    public static string Tooltip(int needsYou) => "theuth · " + AccessibleValue(needsYou);

    /// <summary>The sprite name part: 0…9, then 9plus (<c>tray-&lt;dark|light&gt;-&lt;key&gt;.ico</c>).</summary>
    public static string SpriteKey(int needsYou) => needsYou <= 0 ? "0" : needsYou > 9 ? "9plus" : needsYou.ToString(System.Globalization.CultureInfo.InvariantCulture);
}
