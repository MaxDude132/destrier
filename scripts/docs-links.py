#!/usr/bin/env python3
"""mdBook preprocessor for the documentation site (see book.toml).

The site publishes only docs/, so a link from a page to a file elsewhere in
the repository, such as [Dockerfile](../deploy/Dockerfile), would be broken
there. This rewrites each such link to the file on GitHub. Links between
pages, and links to other sites, are left alone, so the Markdown files keep
working when read on GitHub. Links to a README.md are pointed at the index.html mdBook makes of it. It also gives each numbered item of
spec-questions.md an anchor (#item-58), for the decision log.
"""

import json
import posixpath
import re
import sys

REPOSITORY = "https://github.com/MaxDude132/murmurlang/blob/main/"
LINK = re.compile(r"\]\(([^)\s]+)\)")
ITEM = re.compile(r"^(\d+)\. ", re.MULTILINE)


def rewrite(content, source_path):
    folder = posixpath.dirname(source_path)

    def replace(match):
        target = match.group(1)
        if re.match(r"^[a-z]+:|^#|^/", target):
            return match.group(0)
        path, _, anchor = target.partition("#")
        resolved = posixpath.normpath(posixpath.join("docs", folder, path))
        if resolved.startswith("docs/") or resolved == "docs":
            # mdBook makes each README.md the index.html of its folder.
            if posixpath.basename(path) == "README.md":
                index = posixpath.join(posixpath.dirname(path), "index.md")
                return "](" + index + ("#" + anchor if anchor else "") + ")"
            return match.group(0)
        url = REPOSITORY + resolved + ("#" + anchor if anchor else "")
        return "](" + url + ")"

    return LINK.sub(replace, content)


def number_items(content):
    """Gives each numbered item of the decision record an anchor, item-N,
    so that the decision log can link to it."""
    return ITEM.sub(lambda match: f'{match.group(1)}. <a id="item-{match.group(1)}"></a>', content)


def visit(items):
    for item in items:
        chapter = item.get("Chapter") if isinstance(item, dict) else None
        if not chapter:
            continue
        source_path = chapter.get("source_path")
        if chapter.get("content") and source_path:
            chapter["content"] = rewrite(chapter["content"], source_path)
            if source_path == "spec-questions.md":
                chapter["content"] = number_items(chapter["content"])
        visit(chapter.get("sub_items", []))


def main():
    if len(sys.argv) > 1 and sys.argv[1] == "supports":
        sys.exit(0)
    _context, book = json.load(sys.stdin)
    visit(book.get("items", book.get("sections", [])))
    json.dump(book, sys.stdout)


if __name__ == "__main__":
    main()
