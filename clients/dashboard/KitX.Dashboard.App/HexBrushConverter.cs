using System.Globalization;
using Avalonia.Data.Converters;
using Avalonia.Media;

namespace KitX.Dashboard.App;

/// <summary>
/// Maps the hex colour strings exposed by the BCL-only view model to Avalonia brushes.
/// Used from XAML compiled bindings; no reflection or runtime type probing.
/// </summary>
public sealed class HexBrushConverter : IValueConverter
{
    public static HexBrushConverter Instance { get; } = new();

    public object? Convert(object? value, Type targetType, object? parameter, CultureInfo culture)
    {
        if (value is string hex && !string.IsNullOrWhiteSpace(hex))
            return new SolidColorBrush(Color.Parse(hex));
        return Brushes.Transparent;
    }

    public object? ConvertBack(object? value, Type targetType, object? parameter, CultureInfo culture) =>
        throw new NotSupportedException();
}
