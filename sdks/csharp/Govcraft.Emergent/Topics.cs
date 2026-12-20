using System.Text;

namespace Govcraft.Emergent;

/// <summary>Emergent topic validation and terminal wildcard matching.</summary>
public static class Topics
{
    private static bool IsNameCharacter(char c) => char.IsAsciiLetterLower(c) || char.IsAsciiDigit(c) || c is '-' or '_';

    /// <summary>Reject names that violate the primitive naming rules.</summary>
    public static void ValidateName(string name)
    {
        if (string.IsNullOrEmpty(name) || name.Length > 64 || !char.IsAsciiLetterLower(name[0])
            || !name.All(IsNameCharacter))
            throw new ArgumentException("Use a lowercase primitive name starting with a letter, up to 64 characters.", nameof(name));
    }

    internal static bool IsMessageType(string? topic) =>
        !string.IsNullOrEmpty(topic) && topic[0] != '.' && topic[^1] != '.' &&
        !topic.Contains("..", StringComparison.Ordinal) && topic.All(c => c == '.' || IsNameCharacter(c));

    /// <summary>Reject invalid publication topics, including wildcards.</summary>
    public static void ValidateMessageType(string messageType)
    {
        if (!IsMessageType(messageType))
            throw new ArgumentException("Expected a dot-separated topic using lowercase letters, digits, '-' or '_'.", nameof(messageType));
    }

    /// <summary>Test an exact topic or terminal wildcard against a message type.</summary>
    public static bool Matches(string topic, string messageType) =>
        topic.EndsWith('*') ? topic.IndexOf('*') == topic.Length - 1 &&
            messageType.AsSpan().StartsWith(topic.AsSpan(0, topic.Length - 1), StringComparison.Ordinal)
            : topic == messageType;

    internal static (string[] Exact, string[] Patterns) Partition(IEnumerable<string> topics)
    {
        List<string> exact = [];
        List<string> patterns = [];
        foreach (var topic in topics.Distinct(StringComparer.Ordinal))
        {
            ArgumentException.ThrowIfNullOrWhiteSpace(topic);
            if (!topic.Contains('*'))
                exact.Add(topic);
            else if (topic.IndexOf('*') == topic.Length - 1 && Encoding.UTF8.GetByteCount(topic) <= 256)
                patterns.Add(topic);
            else
                throw new ArgumentException($"Invalid subscription '{topic}'. Use a single trailing '*' within 256 UTF-8 bytes.", nameof(topics));
        }
        return (exact.ToArray(), patterns.ToArray());
    }
}
