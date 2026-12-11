#!/usr/bin/env python3
"""Release bookkeeping for the workflows in .github/workflows.

  release.py notes <version>    print the CHANGELOG.md section of <version>;
                                fails if there is none or it is empty
  release.py bump <what>        <what>: patch, minor, major, or an exact
                                version. Sets the version in Cargo.toml, turns
                                the Unreleased section of CHANGELOG.md into
                                the section of that version and starts a new
                                Unreleased section. Prints the new version.

Both read and write files in the current directory.
"""
import datetime
import re
import sys

CHANGELOG = "CHANGELOG.md"
MANIFEST = "Cargo.toml"


def fail(message):
    sys.exit(f"release.py: {message}")


def section(text, title):
    """(start, body start, end) of the `## <title>` section, or None."""
    heading = re.search(rf"^## \[?{re.escape(title)}\]?(?=\s|$).*$", text, re.M)
    if not heading:
        return None
    following = re.search(r"^## ", text[heading.end():], re.M)
    end = heading.end() + following.start() if following else len(text)
    return heading.start(), heading.end(), end


def notes(version):
    text = open(CHANGELOG, encoding="utf-8").read()
    found = section(text, version)
    if not found:
        fail(f"{CHANGELOG} has no section for {version} (expected a line starting with `## [{version}]`)")
    body = text[found[1]:found[2]].strip()
    if not body:
        fail(f"the {CHANGELOG} section for {version} is empty")
    return body


def current_version(manifest):
    # The first `version = "..."` after [package]; dependencies come later.
    package = manifest.index("[package]")
    found = re.compile(r'^version = "([^"]+)"$', re.M).search(manifest, package)
    if not found:
        fail(f"cannot find the package version in {MANIFEST}")
    return found


def bump(what):
    manifest = open(MANIFEST, encoding="utf-8").read()
    found = current_version(manifest)
    old = found.group(1)
    numbers = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)", old)
    if not numbers:
        fail(f"the current version {old} is not of the form X.Y.Z")
    major, minor, patch = (int(n) for n in numbers.groups())
    if what == "major":
        new = f"{major + 1}.0.0"
    elif what == "minor":
        new = f"{major}.{minor + 1}.0"
    elif what == "patch":
        new = f"{major}.{minor}.{patch + 1}"
    elif re.fullmatch(r"\d+\.\d+\.\d+", what):
        new = what
        # The same version is allowed: that is how the first release is made.
        if tuple(int(n) for n in new.split(".")) < (major, minor, patch):
            fail(f"{new} is lower than the current version {old}")
    else:
        fail(f"`{what}` is not patch, minor, major or a version like 1.2.3")

    changelog = open(CHANGELOG, encoding="utf-8").read()
    if section(changelog, new):
        fail(f"{CHANGELOG} already has a section for {new}")
    unreleased = section(changelog, "Unreleased")
    if not unreleased:
        fail(f"{CHANGELOG} has no `## [Unreleased]` section")
    start, body_start, end = unreleased
    if not changelog[body_start:end].strip():
        fail(f"the Unreleased section of {CHANGELOG} is empty: there is nothing to release")
    today = datetime.datetime.now(datetime.timezone.utc).date().isoformat()
    changelog = changelog[:start] + f"## [Unreleased]\n\n## [{new}] - {today}" + changelog[body_start:]

    manifest = manifest[:found.start(1)] + new + manifest[found.end(1):]
    open(MANIFEST, "w", encoding="utf-8").write(manifest)
    open(CHANGELOG, "w", encoding="utf-8").write(changelog)
    return new


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] not in ("notes", "bump"):
        fail("usage: release.py notes <version> | release.py bump <patch|minor|major|X.Y.Z>")
    print(notes(sys.argv[2]) if sys.argv[1] == "notes" else bump(sys.argv[2]))
