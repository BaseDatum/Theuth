using Theuth.Companion.Core;
using Xunit;

namespace Theuth.Companion.Core.Tests;

public sealed class NeedsYouDotTests
{
    [Fact]
    public void NeedsYouDot_DarkIndigoIsLegibleOnTheDarkCard()
    {
        var accent = ((byte)0x2C, (byte)0x06, (byte)0xAB);
        Assert.True(NativeLook.Contrast(accent, NeedsYouDot.DarkCard) < NeedsYouDot.MinContrast); // the problem: today's dot
        var dot = NeedsYouDot.Color(accent, dark: true);
        Assert.True(NativeLook.Contrast(dot, NeedsYouDot.DarkCard) >= NeedsYouDot.MinContrast);
        Assert.True(dot.B > dot.R && dot.B > dot.G); // still an indigo-blue, not grey
    }

    [Fact]
    public void NeedsYouDot_LightAppearanceKeepsTheAccentLikeTheMac()
    {
        var accent = ((byte)0x2C, (byte)0x06, (byte)0xAB);
        Assert.Equal(accent, NeedsYouDot.Color(accent, dark: false));
    }
}
