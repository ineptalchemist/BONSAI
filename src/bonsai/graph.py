"""The topic DAG as a picture: a deterministic renderer of fold structure.

``view = fold(log)`` decides *what* the structure is; this module only decides
how it looks. It reads a ``Fold`` and builds a format-neutral ``TopicGraph`` —
nodes plus directed (``subtopic``) and undirected (``see-also``) edges — then
renders that graph to Mermaid, Graphviz DOT, or a plain-text tree. Read-only,
outside the log, and deterministic: the same fold produces byte-identical
output.

Four choices worth keeping in view (D51–D57):

- **Node keys are internal.** Mermaid node ids are constrained to
  ``[A-Za-z_][A-Za-z0-9_]*`` and bonsai topic ids are opaque, so keys are
  assigned ``t0..tN`` in sorted topic-id order and the human label rides in the
  node text. A graph of opaque ids would be unreadable to the person it is for.
- **``see-also`` is one undirected edge.** The fold already renders it
  symmetrically (both directions land in ``Topic.see_also``); emitting both
  would double every peer edge, so each pair is deduped to a single dotted line.
- **A missing member endpoint is a visible stub.** The fold attaches a
  ``subtopic`` edge only to its parent and a ``see-also`` edge to whichever
  endpoints still exist, so a *member* (child or peer) can name a withdrawn
  topic. That becomes a ``(missing)`` node rather than a silently shorter
  graph — the graph's rendering of the condition ``edges`` calls ``(orphaned)``.
  An edge with *no* surviving endpoint (a withdrawn subtopic parent, or both
  peers withdrawn) is absent from the fold entirely; ``edges`` remains the
  event-level truth for that case.
- **The tree is a flattening, not a second graph.** ``--format tree`` renders
  the same ``TopicGraph`` for a terminal with no image renderer: a repeated
  node is printed as ``(shared)`` and not recursed into, a rootless component
  (a historical cycle) is printed as ``(cycle)``, and ``see-also`` pairs are
  listed once as peers. Hierarchy reads well; the peer mesh stays in
  Mermaid/DOT.
"""

from __future__ import annotations

from dataclasses import dataclass

from .fold import Fold

__all__ = ["TopicGraph", "TopicNode", "to_dot", "to_mermaid", "to_tree", "topic_graph"]


@dataclass
class TopicNode:
    """One rendered topic, or a stub standing in for a withdrawn one."""

    key: str  # internal, format-safe id ("t0", "t1", ...)
    label: str  # the human label: a name, or an id when the topic has none
    orphaned: bool = False


@dataclass
class TopicGraph:
    """A format-neutral topic DAG: nodes, directed edges, peer edges."""

    nodes: list[TopicNode]
    subtopic_edges: list[tuple[str, str]]  # (parent key, child key)
    see_also_edges: list[tuple[str, str]]  # (a key, b key), deduped by topic id


def _short(value: str, full: bool) -> str:
    # Same 12-character rule as cli._short; kept local because the CLI imports
    # this module, not the other way round.
    return value if full else value[:12]


def _label(folded: Fold, topic_id: str, *, full: bool) -> str:
    name = folded.topics[topic_id].name
    # An empty name (storable: the gate allows it) must not win over the id —
    # a blank box is exactly the unreadable node D51 exists to prevent.
    return name if name else _short(topic_id, full)


def topic_graph(folded: Fold, *, full: bool = False) -> TopicGraph:
    """Build the topic DAG for rendering; deterministic for one fold.

    Topic ids are sorted before keys are assigned, so the same fold always
    produces the same picture regardless of dict or set iteration order.
    Endpoints naming a topic the fold no longer holds (a withdrawn child or
    peer) become stub nodes with keys continuing the real-topic numbering.
    """
    topic_ids = sorted(folded.topics)
    keys = {topic_id: f"t{index}" for index, topic_id in enumerate(topic_ids)}

    subtopic_pairs: set[tuple[str, str]] = set()
    see_also_pairs: set[tuple[str, str]] = set()
    for topic_id in topic_ids:
        topic = folded.topics[topic_id]
        for child in topic.subtopics:
            subtopic_pairs.add((topic_id, child))
        for peer in topic.see_also:
            # The fold is already symmetric here; sorting the pair dedupes it.
            see_also_pairs.add((topic_id, peer) if topic_id < peer else (peer, topic_id))

    referenced = {endpoint for pair in subtopic_pairs | see_also_pairs for endpoint in pair}
    missing = sorted(referenced - set(keys))

    nodes = [
        TopicNode(key=keys[topic_id], label=_label(folded, topic_id, full=full))
        for topic_id in topic_ids
    ]
    for index, topic_id in enumerate(missing, start=len(topic_ids)):
        keys[topic_id] = f"t{index}"
        nodes.append(
            TopicNode(
                key=keys[topic_id],
                label=f"{_short(topic_id, full)} (missing)",
                orphaned=True,
            )
        )

    return TopicGraph(
        nodes=nodes,
        subtopic_edges=[
            (keys[parent], keys[child]) for parent, child in sorted(subtopic_pairs)
        ],
        see_also_edges=[(keys[a], keys[b]) for a, b in sorted(see_also_pairs)],
    )


def _mermaid_text(label: str) -> str:
    """Encode a label for Mermaid's quoted node syntax, preserving the text.

    Mermaid decodes numeric entities (``#91;``) inside a quoted label, so the
    characters that could end the label, start markup, or be read as an entity
    are encoded rather than replaced: the picture shows the real name and the
    parser never sees a delimiter or a tag. ``#`` goes first so a name that
    already looks like an entity (``#60;``) renders literally. Whitespace is
    collapsed so a stray newline cannot start a new diagram statement.
    """
    text = " ".join(label.split())
    return (
        text.replace("#", "#35;")
        .replace("\\", "#92;")
        .replace('"', "#34;")
        .replace("&", "#38;")
        .replace("<", "#60;")
        .replace(">", "#62;")
        .replace("[", "#91;")
        .replace("]", "#93;")
    )


def to_mermaid(graph: TopicGraph, *, seq: int | None = None) -> str:
    """Render the graph as a Mermaid flowchart (raw — no markdown fence)."""
    keyword = "flowchart TD"
    provenance = "%% bonsai graph - topic DAG"
    if seq is not None:
        provenance += f" (fold at seq {seq})"
    # The diagram keyword leads so consumers that detect the type from the
    # first line (some Obsidian/GitHub paths) never see the comment first.
    lines = [keyword, f"    {provenance}"]
    lines.extend(
        f'    {node.key}["{_mermaid_text(node.label)}"]' for node in graph.nodes
    )
    lines.extend(f"    {parent} --> {child}" for parent, child in graph.subtopic_edges)
    lines.extend(f"    {a} -.- {b}" for a, b in graph.see_also_edges)
    if not graph.nodes:
        lines.append("    %% no topics")
    return "\n".join(lines)


def _dot_text(label: str) -> str:
    """Escape a label for a DOT quoted string; whitespace is collapsed."""
    text = " ".join(label.split())
    return text.replace("\\", "\\\\").replace('"', '\\"')


def to_dot(graph: TopicGraph, *, seq: int | None = None) -> str:
    """Render the graph as Graphviz DOT (``dot -Tsvg``)."""
    provenance = "// bonsai graph - topic DAG"
    if seq is not None:
        provenance += f" (fold at seq {seq})"
    lines = [
        "digraph bonsai {",
        f"    {provenance}",
        "    rankdir=TB;",
        "    node [shape=box];",
    ]
    for node in graph.nodes:
        attributes = f'label="{_dot_text(node.label)}"'
        if node.orphaned:
            attributes += ", style=dashed"
        lines.append(f"    {node.key} [{attributes}];")
    lines.extend(f"    {parent} -> {child};" for parent, child in graph.subtopic_edges)
    lines.extend(
        f"    {a} -> {b} [dir=none, style=dotted];"
        for a, b in graph.see_also_edges
    )
    if not graph.nodes:
        lines.append('    empty [label="no topics"];')
    lines.append("}")
    return "\n".join(lines)


def to_tree(graph: TopicGraph, *, seq: int | None = None) -> str:
    """Render the graph as an indented text tree for a plain terminal.

    A DAG is flattened by first-visit order: a node reached again is printed
    once more as ``(shared)`` and not recursed into, so a multi-parent node and
    a historical subtopic cycle both terminate. A cycle has no root, so any
    still-unseen component is printed as its own group marked ``(cycle)``
    rather than silently dropped. ``see-also`` pairs are listed once at the
    end, because they are peer relations, not hierarchy.
    """
    header = "topic DAG"
    if seq is not None:
        header += f" (fold at seq {seq})"

    labels = {node.key: " ".join(node.label.split()) for node in graph.nodes}
    children: dict[str, list[str]] = {node.key: [] for node in graph.nodes}
    has_parent = dict.fromkeys(children, False)
    for parent, child in graph.subtopic_edges:
        children[parent].append(child)
        has_parent[child] = True

    lines: list[str] = []
    seen: set[str] = set()

    def walk(key: str, prefix: str, last: bool) -> None:
        shared = key in seen
        suffix = "  (shared)" if shared else ""
        lines.append(prefix + ("└── " if last else "├── ") + labels[key] + suffix)
        if shared:
            return
        seen.add(key)
        kids = children[key]
        for index, kid in enumerate(kids):
            walk(kid, prefix + ("    " if last else "│   "), index == len(kids) - 1)

    def group(key: str, marker: str = "") -> None:
        lines.append(labels[key] + marker)
        seen.add(key)
        kids = children[key]
        for index, kid in enumerate(kids):
            walk(kid, "", index == len(kids) - 1)

    roots = [node.key for node in graph.nodes if not has_parent[node.key]]
    for index, root in enumerate(roots):
        if index:
            lines.append("")
        group(root)

    for node in graph.nodes:
        if node.key in seen:
            continue
        if lines:
            lines.append("")
        group(node.key, "  (cycle)")

    if graph.see_also_edges:
        if lines:
            lines.append("")
        lines.append(
            "peers: "
            + ", ".join(
                f"{labels[a]} <-> {labels[b]}" for a, b in graph.see_also_edges
            )
        )

    if not lines:
        lines.append("no topics")
    return "\n".join([header, ""] + lines)
