"""Tests for bonsai.graph — the deterministic topic-DAG renderer."""

import os
import subprocess
import sys
from pathlib import Path

from bonsai.projection.fold import Fold, Topic, fold
from bonsai.projection.graph import to_dot, to_mermaid, to_tree, topic_graph
from bonsai.substrate.log import Accept

# Runs in a fresh interpreter: builds a scripted topic DAG (including a
# withdrawn child) and prints the digest of both renderings. A set-order leak
# is stable within one process, so only separate hash seeds can catch it.
_GRAPH_DIGEST_SCRIPT = '''
import hashlib, sys, tempfile
from pathlib import Path

sys.path.insert(0, "__SRC__")
from bonsai.substrate.cas import CAS
from bonsai.projection.fold import fold
from bonsai.projection.graph import to_dot, to_mermaid, topic_graph
from bonsai.substrate.log import Log

root = Path(tempfile.mkdtemp())
cas = CAS.local(root / "cas")
log = Log(root / "log.db", cas)
add = lambda t, p: log.append({"type": t, "payload": p}, "human")

add("topic-create", {"id": "zeta", "name": "Zeta"})
add("topic-create", {"id": "alpha", "name": "Alpha"})
gone = add("topic-create", {"id": "gone", "name": "Gone"})
add("edge", {"from": "zeta", "to": "alpha", "relation": "subtopic"})
add("edge", {"from": "alpha", "to": "zeta", "relation": "see-also"})
add("edge", {"from": "zeta", "to": "gone", "relation": "subtopic"})
add("withdraw", {"target": gone.event.hash, "reason": "replaced"})

folded = fold(log)
graph = topic_graph(folded)
both = to_mermaid(graph, seq=folded.seq) + "\\n---\\n" + to_dot(graph, seq=folded.seq)
print(hashlib.sha256(both.encode()).hexdigest())
'''


def topic(log, topic_id, name=None):
    payload = {"id": topic_id}
    if name is not None:
        payload["name"] = name
    result = log.append({"type": "topic-create", "payload": payload}, "human")
    assert isinstance(result, Accept)
    return result.event


def edge(log, frm, to, relation="subtopic"):
    result = log.append(
        {"type": "edge", "payload": {"from": frm, "to": to, "relation": relation}},
        "human",
    )
    assert isinstance(result, Accept)
    return result.event


def withdraw(log, target):
    result = log.append(
        {"type": "withdraw", "payload": {"target": target, "reason": "replaced"}},
        "human",
    )
    assert isinstance(result, Accept)
    return result.event


def test_node_keys_follow_sorted_topic_ids(log):
    topic(log, "zeta", "Zeta")
    topic(log, "alpha", "Alpha")
    graph = topic_graph(fold(log))
    assert [(node.key, node.label) for node in graph.nodes] == [
        ("t0", "Alpha"),
        ("t1", "Zeta"),
    ]


def test_unnamed_topic_falls_back_to_a_truncated_id(log):
    topic(log, "a-long-opaque-topic-id")
    assert topic_graph(fold(log)).nodes[0].label == "a-long-opaqu"


def test_full_keeps_the_whole_id(log):
    topic(log, "a-long-opaque-topic-id")
    assert topic_graph(fold(log), full=True).nodes[0].label == "a-long-opaque-topic-id"


def test_empty_name_falls_back_to_the_id(log):
    topic(log, "empty-name", "")
    assert topic_graph(fold(log)).nodes[0].label == "empty-name"


def test_a_long_name_is_not_truncated(log):
    name = "A name far longer than twelve characters"
    topic(log, "short-id", name)
    assert topic_graph(fold(log)).nodes[0].label == name


def test_subtopic_is_directed_and_see_also_is_one_undirected_edge(log):
    topic(log, "retrieval", "Retrieval")
    topic(log, "memory", "Memory")
    edge(log, "retrieval", "memory", "subtopic")
    edge(log, "retrieval", "memory", "see-also")
    graph = topic_graph(fold(log))
    assert graph.subtopic_edges == [("t1", "t0")]  # memory=t0, retrieval=t1
    assert graph.see_also_edges == [("t0", "t1")]
    rendered = to_mermaid(graph, seq=4)
    assert "t1 --> t0" in rendered
    assert rendered.count(" -.- ") == 1


def test_duplicate_identical_edges_collapse(log):
    topic(log, "a", "A")
    topic(log, "b", "B")
    edge(log, "a", "b", "subtopic")
    edge(log, "a", "b", "subtopic")
    graph = topic_graph(fold(log))
    assert graph.subtopic_edges == [("t0", "t1")]


def test_self_see_also_renders_one_self_loop(log):
    topic(log, "a", "A")
    edge(log, "a", "a", "see-also")
    graph = topic_graph(fold(log))
    assert graph.see_also_edges == [("t0", "t0")]
    assert "t0 -.- t0" in to_mermaid(graph)


def test_withdrawn_child_becomes_a_visible_stub(log):
    topic(log, "memory", "Memory")
    dead = topic(log, "dead", "Dead")
    edge(log, "memory", "dead", "subtopic")
    withdraw(log, dead.hash)
    graph = topic_graph(fold(log))
    stub = graph.nodes[-1]
    assert stub.orphaned is True
    assert stub.label == "dead (missing)"
    assert graph.subtopic_edges == [("t0", stub.key)]


def test_withdrawn_see_also_peer_becomes_a_stub(log):
    topic(log, "memory", "Memory")
    dead = topic(log, "dead", "Dead")
    edge(log, "memory", "dead", "see-also")
    withdraw(log, dead.hash)
    graph = topic_graph(fold(log))
    assert graph.nodes[-1].label == "dead (missing)"
    assert graph.see_also_edges == [("t1", "t0")]


def test_withdrawn_subtopic_parent_leaves_no_edge(log):
    """The fold attaches a subtopic edge only to the parent; a withdrawn parent
    takes the whole edge with it (``edges`` is the event-level truth)."""
    parent = topic(log, "parent", "Parent")
    topic(log, "child", "Child")
    edge(log, "parent", "child", "subtopic")
    withdraw(log, parent.hash)
    graph = topic_graph(fold(log))
    assert [node.label for node in graph.nodes] == ["Child"]
    assert graph.subtopic_edges == []
    assert graph.see_also_edges == []


def test_multiple_stubs_are_numbered_after_the_real_topics(log):
    topic(log, "m", "M")
    topic(log, "z", "Z")
    dead_a = topic(log, "a")
    dead_b = topic(log, "dead")
    edge(log, "m", "a", "subtopic")
    edge(log, "m", "dead", "subtopic")
    withdraw(log, dead_a.hash)
    withdraw(log, dead_b.hash)
    graph = topic_graph(fold(log))
    assert [(node.key, node.label, node.orphaned) for node in graph.nodes] == [
        ("t0", "M", False),
        ("t1", "Z", False),
        ("t2", "a (missing)", True),
        ("t3", "dead (missing)", True),
    ]


def test_empty_fold_renders_a_valid_empty_diagram(log):
    graph = topic_graph(fold(log))
    assert to_mermaid(graph, seq=0) == (
        "flowchart TD\n"
        "    %% bonsai graph - topic DAG (fold at seq 0)\n"
        "    %% no topics"
    )
    assert to_dot(graph, seq=0) == (
        "digraph bonsai {\n"
        "    // bonsai graph - topic DAG (fold at seq 0)\n"
        "    rankdir=TB;\n"
        "    node [shape=box];\n"
        '    empty [label="no topics"];\n'
        "}"
    )


def test_mermaid_encodes_special_characters_without_losing_them(log):
    # Whitespace collapses; the rest must survive the parser as literal text.
    topic(log, "quoted", 'Say "hi" [now] & <b>x</b> \\back C# 日本')
    rendered = to_mermaid(topic_graph(fold(log)))
    assert (
        't0["Say #34;hi#34; #91;now#93; #38; #60;b#62;x#60;/b#62; '
        '#92;back C#35; 日本"]'
    ) in rendered


def test_dot_escapes_quotes_and_collapses_whitespace(log):
    topic(log, "quoted", 'Say "hi" \\back\nbreak\ttab')
    rendered = to_dot(topic_graph(fold(log)))
    assert 'label="Say \\"hi\\" \\\\back break tab"' in rendered
    assert "break\ntab" not in rendered
    assert "break\ttab" not in rendered


def test_golden_render_is_stable(log):
    topic(log, "memory", "Memory")
    topic(log, "retrieval", "Retrieval")
    dead = topic(log, "dead", "Dead")
    edge(log, "retrieval", "memory", "subtopic")
    edge(log, "retrieval", "memory", "see-also")
    edge(log, "retrieval", "dead", "subtopic")
    withdraw(log, dead.hash)
    folded = fold(log)
    graph = topic_graph(folded)
    assert to_mermaid(graph, seq=folded.seq) == (
        "flowchart TD\n"
        "    %% bonsai graph - topic DAG (fold at seq 7)\n"
        '    t0["Memory"]\n'
        '    t1["Retrieval"]\n'
        '    t2["dead (missing)"]\n'
        "    t1 --> t2\n"
        "    t1 --> t0\n"
        "    t0 -.- t1"
    )
    assert to_dot(graph, seq=folded.seq) == (
        "digraph bonsai {\n"
        "    // bonsai graph - topic DAG (fold at seq 7)\n"
        "    rankdir=TB;\n"
        "    node [shape=box];\n"
        '    t0 [label="Memory"];\n'
        '    t1 [label="Retrieval"];\n'
        '    t2 [label="dead (missing)", style=dashed];\n'
        "    t1 -> t2;\n"
        "    t1 -> t0;\n"
        "    t0 -> t1 [dir=none, style=dotted];\n"
        "}"
    )


def test_rendering_is_deterministic_across_hash_seeds():
    """D54: node/edge order must not depend on set iteration (PYTHONHASHSEED)."""
    src = str(Path(__file__).resolve().parent.parent / "src")
    script = _GRAPH_DIGEST_SCRIPT.replace("__SRC__", src)

    digests = set()
    for seed in ("0", "1", "987654"):
        completed = subprocess.run(
            [sys.executable, "-c", script],
            capture_output=True,
            text=True,
            check=True,
            env={**os.environ, "PYTHONHASHSEED": seed},
        )
        digests.add(completed.stdout.strip())

    assert len(digests) == 1, digests
    digest = next(iter(digests))
    assert len(digest) == 64 and all(c in "0123456789abcdef" for c in digest), digest


def _fold_with(topics: dict[str, Topic], seq: int = 3) -> Fold:
    """A fold with just topics and edges, for logs the gate cannot produce."""
    return Fold(
        seq=seq,
        topics=topics,
        membership={},
        artifacts={},
        beliefs={},
        links=[],
        facts={},
        names={},
        sensitivity={},
        misc=[],
    )


def test_tree_is_a_flattened_hierarchy_with_peers(log):
    topic(log, "memory", "Memory")
    topic(log, "retrieval", "Retrieval")
    dead = topic(log, "dead", "Dead")
    edge(log, "retrieval", "memory", "subtopic")
    edge(log, "retrieval", "memory", "see-also")
    edge(log, "retrieval", "dead", "subtopic")
    withdraw(log, dead.hash)
    rendered = to_tree(topic_graph(fold(log)), seq=7)
    assert rendered == (
        "topic DAG (fold at seq 7)\n"
        "\n"
        "Retrieval\n"
        "├── dead (missing)\n"
        "└── Memory\n"
        "\n"
        "peers: Memory <-> Retrieval"
    )


def test_tree_marks_a_shared_node_once(log):
    topic(log, "a", "A")
    topic(log, "b", "B")
    topic(log, "c", "C")
    edge(log, "a", "c", "subtopic")
    edge(log, "b", "c", "subtopic")
    rendered = to_tree(topic_graph(fold(log)), seq=5)
    assert rendered == (
        "topic DAG (fold at seq 5)\n"
        "\n"
        "A\n"
        "└── C\n"
        "\n"
        "B\n"
        "└── C  (shared)"
    )


def test_tree_empty_fold():
    rendered = to_tree(topic_graph(_fold_with({}, seq=0)), seq=0)
    assert rendered == "topic DAG (fold at seq 0)\n\nno topics"


def test_tree_collapses_whitespace_in_labels(log):
    topic(log, "a", "line\nbreak\ttab")
    rendered = to_tree(topic_graph(fold(log)), seq=1)
    assert rendered == "topic DAG (fold at seq 1)\n\nline break tab"


def test_tree_prints_a_rootless_cycle_instead_of_dropping_it():
    folded = _fold_with(
        {
            "a": Topic(id="a", name="A", subtopics={"b"}),
            "b": Topic(id="b", name="B", subtopics={"a"}),
        }
    )
    rendered = to_tree(topic_graph(folded), seq=3)
    assert rendered == (
        "topic DAG (fold at seq 3)\n"
        "\n"
        "A  (cycle)\n"
        "└── B\n"
        "    └── A  (shared)"
    )
