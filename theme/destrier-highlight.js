// Syntax colors for ```destrier blocks on the documentation site.
// mdBook bundles highlight.js 10, which does not know Destrier, so this
// registers the language and colors the blocks again once the page loads.
(function () {
    if (typeof hljs === "undefined") {
        return;
    }
    hljs.registerLanguage("destrier", function (hljs) {
        var interpolation = {
            className: "subst",
            begin: /\{/,
            end: /\}/,
            keywords: "",
        };
        var string = {
            className: "string",
            begin: /"/,
            end: /"/,
            contains: [{ begin: /\\[\\"ntr{]/ }, interpolation],
        };
        interpolation.contains = [string, hljs.C_NUMBER_MODE];
        // `r"..."` and `r#"..."#`: no escapes, no interpolation.
        var raw = {
            className: "string",
            variants: [
                { begin: /\br#"/, end: /"#/ },
                { begin: /\br"/, end: /"/ },
            ],
        };
        return {
            name: "Destrier",
            aliases: ["dst"],
            keywords: {
                keyword:
                    "fun class enum type match if else for in return fail atomic from import " +
                    "private expose is database table view trigger on migrate open after " +
                    "destructive data unique cascade clear restrict",
                literal: "true false none self",
                built_in:
                    "Int Float Bool String Bytes Unit List Map Set Pair Generator Never print " +
                    "read_line panic eprint expect",
            },
            contains: [
                hljs.C_LINE_COMMENT_MODE,
                hljs.C_BLOCK_COMMENT_MODE,
                raw,
                string,
                { className: "number", begin: /\b\d+(\.\d+)?([eE][+-]?\d+)?\b/ },
                { className: "meta", begin: /@[A-Za-z_][\w.]*/ },
                // `store` declares a store only before a name and `:`.
                { className: "keyword", begin: /\bstore(?=\s+[A-Z]\w*\s*:)/ },
                // `with name = value {`, not the `.with(...)` copy.
                { className: "keyword", begin: /\bwith(?=\s+[A-Za-z_]\w*\s*=(?!=))/ },
                // `foreign "m" {`, `handle Name = "release"` and `pure fun` in it.
                { className: "keyword", begin: /^\s*foreign(?=\s*")/m },
                { className: "keyword", begin: /^\s*handle(?=\s+[A-Za-z_]\w*\s*=)/m },
                { className: "keyword", begin: /^\s*pure(?=\s+fun\b)/m },
                { className: "title", begin: /\b[A-Z][A-Za-z0-9]*\b/, relevance: 0 },
                { className: "operator", begin: /\?\?|->|=>|\.\.=?|\.\.\./, relevance: 0 },
            ],
        };
    });
    document.querySelectorAll("code.language-destrier").forEach(function (block) {
        block.textContent = block.textContent;
        hljs.highlightBlock(block);
    });
})();
