"""Make the sample databases that come with a release (developer tool, needs Python 3.14+).

    python scripts/make-starter.py --cli target/release/chess-cloud.exe

Downloads tournament games from https://database.lichess.org into dist/starter-downloads, checks them,
and writes dist/starter. package-release.ps1 puts that folder in the release. The games are
CC BY-SA 4.0 and must keep their credit (SOURCES.txt).
"""
import argparse
import compression.zstd as zstd
import hashlib
import json
import re
import shutil
import subprocess
import sys
import urllib.request
from pathlib import Path

DIST = Path(__file__).resolve().parent.parent / "dist"
SITE = "https://database.lichess.org/"
MIN_ELO = 2300
# The reference database: this many of the newest games between players of this rating.
TOP_GAMES, TOP_ELO = 1000, 2600
SAMPLE_GAMES = 25
TAGS = ("Event", "Site", "Date", "Round", "White", "Black", "Result", "WhiteElo", "BlackElo",
        "WhiteTitle", "BlackTitle", "ECO", "TimeControl", "GameURL")
TAG = re.compile(r'^\[(\w+) "(.*)"\]$')


def fetch(folder, name):
    path = folder / name
    sums = urllib.request.urlopen(f"{SITE}broadcast/sha256sums.txt", timeout=60).read().decode()
    want = next(line.split()[0] for line in sums.splitlines() if line.endswith(name))
    if not path.is_file():
        print("Downloading", name)
        with urllib.request.urlopen(f"{SITE}broadcast/{name}", timeout=60) as r, open(path, "wb") as f:
            shutil.copyfileobj(r, f)
    if hashlib.sha256(path.read_bytes()).hexdigest() != want:
        path.unlink()
        sys.exit(f"{name} did not arrive intact. Run this again.")
    return path


def games(path):
    with zstd.open(path, "rt", encoding="utf-8", errors="replace") as f:
        tags, moves = {}, []
        for line in f:
            line = line.rstrip("\n")
            tag = None if moves else TAG.match(line)
            if tag:
                tags[tag[1]] = tag[2]
            elif line:
                moves.append(line)
            elif moves:
                yield tags, "\n".join(moves)
                tags, moves = {}, []
        if moves:
            yield tags, "\n".join(moves)


def number(text):
    return int(text) if text and text.isdigit() else 0


def blitz(tags):
    """Broadcasts give the time per player in seconds or in minutes, or only name the event."""
    base = re.match(r"(\d+)(\+\d+)?$", tags.get("TimeControl", ""))
    minutes = int(base[1]) / (60 if int(base[1]) >= 60 else 1) if base else 60
    return minutes < 10 or re.search("blitz|bullet|armageddon", tags["Event"], re.I)


def plain(moves):
    """Moves only: no comments, clock times, variations or marks."""
    moves = re.sub(r"\{[^}]*\}", "", moves)
    while re.search(r"\([^()]*\)", moves):
        moves = re.sub(r"\([^()]*\)", "", moves)
    moves = re.sub(r"\$\d+|(?<=[a-h1-8KQRBNO+#=])[!?]+|\d+\.\.\.", "", moves)
    return " ".join(moves.split())


def pgn(tags, moves):
    lines, line = [], ""
    for word in moves.split():
        if len(line) + len(word) > 78:
            lines.append(line)
            line = ""
        line = f"{line} {word}".strip()
    head = "".join(f'[{t} "{tags[t]}"]\n' for t in TAGS if tags.get(t))
    return head + "\n" + "\n".join(lines + [line]) + "\n\n"


def write(path, found):
    path.write_text("".join(pgn(*g) for g in found), encoding="utf-8", newline="\n")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--cli", type=Path, required=True, help="chess-cloud.exe or chess-cloud-cli.exe")
    ap.add_argument("--months", nargs="+", default=[f"2026-{m:02}" for m in range(7, 12)])
    ap.add_argument("--leave-out", nargs="*", default=[], help="players whose games to leave out")
    args = ap.parse_args()
    downloads, out = DIST / "starter-downloads", DIST / "starter"
    downloads.mkdir(parents=True, exist_ok=True)

    found = []
    for month in args.months:
        for tags, moves in games(fetch(downloads, f"lichess_db_broadcast_{month}.pgn.zst")):
            players = tags.get("White"), tags.get("Black")
            # People only (engines have no FIDE number), from the normal starting position.
            if (tags.get("Variant") != "Standard" or "FEN" in tags or tags.get("Result") == "*"
                    or not (number(tags.get("WhiteFideId")) and number(tags.get("BlackFideId")))
                    or min(number(tags.get("WhiteElo")), number(tags.get("BlackElo"))) < MIN_ELO
                    or any(p in args.leave_out for p in players)):
                continue
            moves = plain(moves)
            if len(moves.split()) < 30:
                continue
            tags["Event"] = tags.get("BroadcastName") or tags["Event"]
            # Talon would take a Lichess address here for an online game, and hide it by default.
            tags["Site"] = "?"
            # Blitz is hidden by default too.
            if not blitz(tags):
                found.append((tags, moves))
    found.sort(key=lambda g: (g[0]["Date"], g[0].get("UTCTime", "")), reverse=True)

    def rating(game):
        return min(number(game[0]["WhiteElo"]), number(game[0]["BlackElo"]))

    top = [g for g in found if rating(g) >= TOP_ELO][:TOP_GAMES]
    # Varied: every game has another opening and other players, from as many events as possible.
    sample, used, events = [], {id(g) for g in top}, {}
    seen = set()
    for game in sorted(found, key=rating, reverse=True):
        tags = game[0]
        new = {tags["White"], tags["Black"], tags.get("ECO", "?")[:2]}
        if id(game) in used or new & seen or events.get(tags["Event"], 0) >= 2:
            continue
        seen |= new
        events[tags["Event"]] = events.get(tags["Event"], 0) + 1
        sample.append(game)
        if len(sample) == SAMPLE_GAMES:
            break

    shutil.rmtree(out, ignore_errors=True)
    (out / "MyWork").mkdir(parents=True)
    write(out / "MyWork" / "Sample Database.pgn", sample)
    # Empty, ready for the user's own games. Sync saves to OnlineGames.pgn.
    for name in ("My Games.pgn", "OnlineGames.pgn"):
        (out / "MyWork" / name).touch()
    source = "Lichess broadcasts.pgn"  # Talon stores this name, so it must not be a path on this PC
    write(downloads / source, top)
    subprocess.run([args.cli.resolve(), "db", "import-pgn", source, "--out", out / "starter-db"],
                   cwd=downloads, check=True, stdout=subprocess.DEVNULL)
    total = json.loads((out / "starter-db" / "meta.json").read_text(encoding="utf-8"))["total_games"]
    (out / "SOURCES.txt").write_text(f"""Sample databases included with Talon

Sample Reference Games ({total:,} recent games between players rated {TOP_ELO} or higher)
Sample Database ({len(sample)} games)

Both are from the Lichess broadcasts database: https://database.lichess.org/#broadcasts
License: Creative Commons Attribution-ShareAlike 4.0, https://creativecommons.org/licenses/by-sa/4.0/
Changes: a selection of games was made, and comments, clock times and engine evaluations were
removed. In Sample Database.pgn, each game's GameURL links to the original.
These files, as changed, are shared under the same license.

Lichess does not endorse Talon.
""", encoding="utf-8", newline="\r\n")
    size = sum(f.stat().st_size for f in out.rglob("*") if f.is_file())
    print(f"{out}: {total} reference and {len(sample)} sample games, {size / 1e6:.1f} MB")


if __name__ == "__main__":
    main()
