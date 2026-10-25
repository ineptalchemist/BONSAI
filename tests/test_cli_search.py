"""CLI search output: what each hit line shows, and when."""

from bonsai.cli import main


def test_cli_search_fact_line_names_the_value_once(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "--author", "human", "fact", "paper.count", "name", "three"]) == 0
    capsys.readouterr()

    # a claim match: the snippet would only repeat the claim
    assert main(["--root", root, "search", "count"]) == 0
    out = capsys.readouterr().out
    assert "fact      paper.count = 'three'" in out
    assert '"paper.count"' not in out

    # a value match: the snippet would only repeat the value
    assert main(["--root", root, "search", "three"]) == 0
    out = capsys.readouterr().out
    fact_line = next(
        line.strip() for line in out.splitlines() if line.strip().startswith("fact")
    )
    assert fact_line == "fact      paper.count = 'three'"

    # a reason match does add information, so its snippet stays
    assert main([
        "--root", root, "--author", "human", "fact", "boot.loader", "choice",
        "grub", "--reason", "legacy MBR",
    ]) == 0
    capsys.readouterr()
    assert main(["--root", root, "search", "MBR"]) == 0
    assert 'fact      boot.loader = \'grub\'  "legacy MBR"' in capsys.readouterr().out
