#!/usr/bin/env python3
"""Fetch and patch vendor/matsuri + vendor/gamedata for hachimi_ura_pc."""

import glob
import json
import os
import re
import shutil
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
VENDOR = os.path.join(ROOT, "vendor")
MATSURI_DIR = os.path.join(VENDOR, "matsuri")
GAMEDATA_DIR = os.path.join(VENDOR, "gamedata")
EXTRA_PATH = os.path.join(ROOT, "scripts", "extra_gamedata.json")


def run(cmd, cwd=None):
    print("+", " ".join(cmd))
    subprocess.run(cmd, cwd=cwd, check=True)


def main() -> int:
    # Windows runners default stdout to cp1252; card names include CJK characters.
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8", errors="replace")
        except (AttributeError, ValueError):
            pass
    os.makedirs(VENDOR, exist_ok=True)

    if not os.path.exists(os.path.join(MATSURI_DIR, ".git")):
        run(
            [
                "git",
                "clone",
                "--depth",
                "1",
                "https://github.com/umaai-project/umaai-matsuri.git",
                MATSURI_DIR,
            ]
        )

    umaai_next = os.path.join(MATSURI_DIR, "umaai_next")
    if not os.path.exists(os.path.join(umaai_next, "Cargo.toml")):
        try:
            run(
                ["git", "submodule", "update", "--init", "--depth", "1", "umaai_next"],
                cwd=MATSURI_DIR,
            )
        except subprocess.CalledProcessError:
            shutil.rmtree(umaai_next, ignore_errors=True)
            run(
                [
                    "git",
                    "clone",
                    "--depth",
                    "1",
                    "https://github.com/umaai-project/umaai-next.git",
                    umaai_next,
                ]
            )

    os.makedirs(GAMEDATA_DIR, exist_ok=True)
    src_gd = os.path.join(umaai_next, "gamedata")
    for p in glob.glob(os.path.join(src_gd, "*.json")):
        shutil.copy2(p, GAMEDATA_DIR)

    required_gd = [
        "constants.json",
        "umaDB.json",
        "cardDB.json",
        "events.json",
        "text_data_dict.json",
        "manifest.json",
    ]
    for fn in required_gd:
        full = os.path.join(GAMEDATA_DIR, fn)
        if not os.path.isfile(full) or os.path.getsize(full) == 0:
            print(f"ERROR: missing gamedata/{fn}", file=sys.stderr)
            return 1

    required_data = [
        "scenario_matsuri.json",
        "matsuri_config.toml",
        "ai_config.toml",
        "distilled.toml",
    ]
    for fn in required_data:
        full = os.path.join(MATSURI_DIR, "data", fn)
        if not os.path.isfile(full) or os.path.getsize(full) == 0:
            print(f"ERROR: missing matsuri/data/{fn}", file=sys.stderr)
            return 1

    if os.path.isfile(EXTRA_PATH):
        extra = json.load(open(EXTRA_PATH, encoding="utf-8"))
        card_path = os.path.join(GAMEDATA_DIR, "cardDB.json")
        cards = json.load(open(card_path, encoding="utf-8"))
        added_cards = []
        for k, v in extra.get("cards", {}).items():
            if k not in cards:
                cards[k] = v
                added_cards.append(k)
        with open(card_path, "w", encoding="utf-8") as f:
            json.dump(cards, f, ensure_ascii=False)
        print(f"cardDB.json: +{len(added_cards)} cards ({added_cards}), total={len(cards)}")

        td_path = os.path.join(GAMEDATA_DIR, "text_data_dict.json")
        td = json.load(open(td_path, encoding="utf-8"))
        cat6 = td.setdefault("6", {})
        added_ch = []
        for k, v in extra.get("text_data_6", {}).items():
            if k not in cat6:
                cat6[k] = v
                added_ch.append(f"{k}:{v}")
        with open(td_path, "w", encoding="utf-8") as f:
            json.dump(td, f, ensure_ascii=False)
        print(f"text_data_dict.json[6]: +{len(added_ch)} charas ({added_ch})")

    for p in glob.glob(os.path.join(umaai_next, "crates", "*", "Cargo.toml")):
        txt = open(p, encoding="utf-8").read()
        new_txt = re.sub(
            r"(=\s*\{\s*workspace\s*=\s*true\s*),\s*default-features\s*=\s*false",
            r"\1",
            txt,
        )
        if new_txt != txt:
            open(p, "w", encoding="utf-8").write(new_txt)
            print("patched workspace override:", p)

    print("vendor setup complete.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
