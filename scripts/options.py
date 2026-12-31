"""Update the GNU option spellings used for parsing and coverage reports."""
import pathlib
import re
import sys

source = pathlib.Path(sys.argv[1]).read_text()
assert "$Global::version = 20261222;" in source
table = source.split("sub options_completion_hash() {", 1)[1].split("\n}", 1)[0]
table = re.sub(r"(?m)^\s*#.*$", "", table)
# GNU keeps these entries for legacy diagnostics. Omit the entire row,
# including aliases, from both the parser and the compatibility report.
table, skipped = re.subn(r"(?m)^.*\$opt::(?:retired|tollef)\b.*$", "", table)
assert skipped == 11
table = re.sub(r"""['"]\.\s*['"]""", "", table)
specs = re.findall(r"""(?m)^\s*\(?['"]([\w|-]+(?:[=:][sif])?)(?=\[|['"])""", table)
assert len(specs) > 140
# Exclude these entries and their aliases from the local CLI.
specs.remove("bibtex|citation")
specs.remove("exit|x")
specs.remove("gnu")
specs.remove("session")
specs.remove("will-cite|willcite|nn|nonotice|no-notice")
pathlib.Path("src/gnu-options.txt").write_text("\n".join(sorted(set(specs))) + "\n")
