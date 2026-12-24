import Foundation

/// Mise au propre des notes de version de GitHub : SwiftUI n'affiche que le Markdown en ligne
/// (gras, liens, code), pas les titres, citations et paragraphes repliés à 120 colonnes.
public enum ReleaseNotes {
    /// Notes affichables ; seuls les liens vers GitHub restent cliquables (le texte vient du réseau).
    public static func attributed(_ markdown: String) -> AttributedString {
        let clean = text(markdown)
        let options = AttributedString.MarkdownParsingOptions(
            interpretedSyntax: .inlineOnlyPreservingWhitespace)
        guard var out = try? AttributedString(markdown: clean, options: options) else {
            return AttributedString(clean)
        }
        let refused = out.runs.filter { $0.link != nil && !isGitHub($0.link) }.map(\.range)
        for range in refused { out[range].link = nil }
        return out
    }

    private static func isGitHub(_ link: URL?) -> Bool {
        link?.scheme == "https" && link?.host() == "github.com" && link?.user() == nil
    }

    public static func text(_ markdown: String) -> String {
        var out: [String] = []
        var joinable = false
        for raw in markdown.split(separator: "\n", omittingEmptySubsequences: false) {
            var line = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            if line.hasPrefix(">") { line = String(line.dropFirst()).trimmingCharacters(in: .whitespaces) }
            if line.hasPrefix("[!"), line.hasSuffix("]") { continue }
            if line.hasPrefix("#") {
                let title = line.drop { $0 == "#" }.trimmingCharacters(in: .whitespaces)
                out.append("**\(title)**")
                joinable = false
                continue
            }
            let item = line.hasPrefix("- ") || line.hasPrefix("* ") || line.first?.isNumber == true
            if item {
                out.append(line.hasPrefix("- ") || line.hasPrefix("* ") ? "• " + line.dropFirst(2) : line)
            } else if joinable, !line.isEmpty, !line.hasPrefix("|") {
                out[out.count - 1] += " " + line
            } else {
                out.append(line)
            }
            joinable = !line.isEmpty && !line.hasPrefix("|")
        }
        return out.joined(separator: "\n")
    }
}
