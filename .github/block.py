"""Prints the one block of code in a document that begins with a text: `block.py README.md 'docker run'`.

Of a Markdown file these are the blocks between ```, of an HTML file those in <pre>.
"""

import html
import re
import sys

path, start = sys.argv[1:]
text = open(path, encoding="utf-8").read()
if path.endswith(".html"):
    found = re.findall(r"<pre\b[^>]*>(.*?)</pre>", text, re.DOTALL)
    blocks = [html.unescape(re.sub(r"<[^>]*>", "", block)).strip() for block in found]
else:
    blocks = re.findall(r"^```[^\n]*\n(.*?)\n```$", text, re.DOTALL | re.MULTILINE)
fitting = [block for block in blocks if block.startswith(start)]
if len(fitting) != 1:
    sys.exit(f"{path} has {len(fitting)} blocks that begin with {start!r}")
print(fitting[0])
