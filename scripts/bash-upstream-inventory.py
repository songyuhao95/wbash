import argparse
import hashlib
import json
from pathlib import Path
import re
import tarfile


ARCHIVE_SHA256 = "d86b3392c1202e8ff5a423b302e6284db7f8f435ea9f39b5b1b20fd3ac36dfcb"
TEST_DIRECTORY = "bash-4.4/tests/"
EXCLUDED_RUNNERS = {"run-all", "run-minimal", "run-gprof"}
HELPERS = {name: f"{name}.c" for name in ("recho", "zecho", "printenv")}
REFERENCE = re.compile(r"[A-Za-z0-9_][A-Za-z0-9_.-]*")


def inventory(archive_path):
    with archive_path.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
    if digest != ARCHIVE_SHA256:
        raise ValueError(f"Expected the GNU Bash 4.4 release archive, got SHA-256 {digest}")

    with tarfile.open(archive_path, "r:gz") as archive:
        members = {
            member.name.removeprefix(TEST_DIRECTORY): member
            for member in archive.getmembers()
            if member.isfile() and member.name.startswith(TEST_DIRECTORY)
        }
        runners = sorted(
            name for name in members
            if name.startswith("run-") and "/" not in name
            and name not in EXCLUDED_RUNNERS and not name.endswith((".orig", "~"))
        )
        if len(runners) != 79:
            raise ValueError(f"Expected 79 default runners, found {len(runners)}")

        references = set(members) | set(HELPERS)
        groups = {}
        for runner in runners:
            driver = script_lines(archive, members[runner])
            pending = local_references(driver, references) - {runner}
            files = set()
            while pending:
                name = pending.pop()
                if name in files:
                    continue
                files.add(name)
                if name.endswith((".tests", ".sub")):
                    lines = script_lines(archive, members[name])
                    pending.update(local_references(lines, references) - files - {runner})

            groups[runner.removeprefix("run-")] = {
                "driver": members[runner].name,
                "commands": driver,
                "candidate_inputs": sorted(files & members.keys()),
                "candidate_helper_sources": sorted(HELPERS[name] for name in files & HELPERS.keys()),
            }

    return {
        "archive_sha256": digest,
        "default_driver": f"{TEST_DIRECTORY}run-all",
        "groups": groups,
    }


def script_lines(archive, member):
    with archive.extractfile(member) as source:
        return {
            number: line for number, line in enumerate(
                source.read().decode("utf-8", errors="replace").splitlines(), 1
            )
            if line.strip() and not line.lstrip().startswith("#")
        }


def local_references(lines, candidates):
    return {token for line in lines.values() for token in REFERENCE.findall(line)} & candidates


def main():
    parser = argparse.ArgumentParser(description="Index the GNU Bash 4.4 default test drivers.")
    parser.add_argument("archive", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    arguments = parser.parse_args()
    try:
        report = inventory(arguments.archive)
    except (OSError, ValueError, tarfile.TarError) as error:
        parser.error(str(error))
    arguments.output.parent.mkdir(parents=True, exist_ok=True)
    arguments.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"{len(report['groups'])} default GNU Bash 4.4 test groups indexed")


if __name__ == "__main__":
    main()
