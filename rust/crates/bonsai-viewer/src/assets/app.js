/* bonsai-viewer — a self-contained explorer over the bonsai knowledge graph.
 *
 * Flow: Trunk landing -> a topic-DAG graph of one Trunk -> click a topic to
 * fan out its members (a "local graph") -> click a member to read it. The
 * topic DAG uses a Sugiyama-style layered layout (ranks from the roots via the
 * vendored dagre bundle, top-down, crossing reduction, a merged topic placed
 * once); the local view is a radial fan. Rendering is plain SVG, so
 * pan/zoom/drag and Obsidian-style hover focus stay ours. Nodes are
 * dot-and-label glyphs: topics are hollow rings, items are small solid dots.
 * Edges carry no arrowheads; subtopics are solid and see-also is a thin
 * dashed secondary line.
 *
 * JSON API:
 *   GET /api/trunks   -> { trunks: [{name, seq, policy, counts, purpose, current}] }
 *   GET /api/graph?trunk=…&scope=topics                       -> topic DAG
 *   GET /api/graph?trunk=…&focus=topic:X&hops=1               -> local fan
 *   GET /api/content?trunk=…&digest=…                         -> raw note text
 *   GET /api/content?trunk=…&digest=…&source_trunk=…          -> cited Trunk blob
 *   GET /api/external?trunk=…&source=…&digest=…               -> foreign target status
 */

/* global dagre */

const SVG_NS = 'http://www.w3.org/2000/svg';

const ARTIFACT_COLOR = {
  source: '#2e9e5b',
  note: '#8a8f98',
  decision: '#a06cf5',
  schema: '#e08a3c',
};
const STANDING_COLOR = {
  substantiated: '#2e9e5b',
  hypothesis: '#e0b840',
  scarred: '#d04545',
};
const KIND_COLOR = {
  topic: '#4c8bf5',
  artifact: '#7bc96f',
  belief: '#f5c542',
  fact: '#3fb6b0',
  external: '#c084fc',
  missing: '#7a7f88',
};

const EDGE_STYLE = {
  subtopic:    { color: '#6d747f', width: 1.6, dash: null },
  see_also:    { color: '#4f5661', width: 1.0, dash: '4 4' },
  filed:       { color: '#3a4048', width: 1.0, dash: null },
  supports:    { color: '#2e9e5b', width: 1.6, dash: null },
  contradicts: { color: '#d04545', width: 1.6, dash: null },
  supersedes:  { color: '#e08a3c', width: 1.3, dash: '6 3' },
  cites:       { color: '#3fb6b0', width: 1.2, dash: '2 3' },
};

const state = {
  view: 'landing',            // landing | trunk | local
  trunk: null,
  policy: null,
  focus: null,                // center node id in the local view
  nodes: [],
  edges: [],
  nodeById: {},
  pos: {},
  selected: null,
  hover: null,
  k: 1, tx: 0, ty: 0,
  query: '',
  contentToken: 0,
  loading: false,             // a graph request is in flight
  stack: [],                  // navigation history: [{view, trunk, focus}]
  trunks: [],                 // cached /api/trunks rows, stable order for the rail
};

let graphToken = 0;           // increments each loadGraph; stale responses bail

const svg = document.getElementById('graph');
const viewport = document.getElementById('viewport');
const edgesLayer = document.getElementById('edges');
const nodesLayer = document.getElementById('nodes');
const canvasWrap = document.getElementById('canvas-wrap');
const landingEl = document.getElementById('landing');
const graphViewEl = document.getElementById('graphview');
const trunkListEl = document.getElementById('trunk-list');
const railListEl = document.getElementById('rail-list');
const backBtn = document.getElementById('back');
const fitBtn = document.getElementById('fit');
const crumbsEl = document.getElementById('crumbs');
const searchInput = document.getElementById('search');
const statsEl = document.getElementById('stats');
const detailEl = document.getElementById('detail');
const hintEl = document.getElementById('hint');

/* ------------------------------------------------------------- helpers */

function el(tag, attrs = {}) {
  const node = document.createElementNS(SVG_NS, tag);
  for (const [key, value] of Object.entries(attrs)) node.setAttribute(key, value);
  return node;
}

function clamp(v, lo, hi) { return v < lo ? lo : v > hi ? hi : v; }

function escapeHtml(value) {
  return String(value).replace(/[&<>"']/g, (c) => ({
    '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
  }[c]));
}

function truncate(value, limit) {
  const s = String(value);
  return s.length > limit ? s.slice(0, limit - 1) + '…' : s;
}

/// A label that stays unique within the current view: colliding labels get a
/// short id suffix (the topic id tail, or an 8-char digest prefix).
function displayLabel(node, labelCounts) {
  const base = node.label || node.id;
  if ((labelCounts[base] || 0) <= 1) return base;
  const tail = node.id.replace(/^[a-z]+:/, '');
  return base + ' · ' + (node.kind === 'topic' ? tail : tail.slice(0, 8));
}

function nodeColor(node) {
  if (node.kind === 'topic') return KIND_COLOR.topic;
  if (node.kind === 'artifact') return ARTIFACT_COLOR[node.artifact_kind] || KIND_COLOR.artifact;
  if (node.kind === 'belief') return STANDING_COLOR[node.standing] || KIND_COLOR.belief;
  if (node.kind === 'fact') return KIND_COLOR.fact;
  if (node.kind === 'external') return KIND_COLOR.external;
  return KIND_COLOR.missing;
}

function memberTotal(node) {
  const m = node.members;
  return m ? (m.artifact || 0) + (m.belief || 0) + (m.fact || 0) : 0;
}

function nodeLabel(id) {
  const node = state.nodeById[id];
  return node ? node.label || node.id : id;
}

function nodeKind(id) {
  const node = state.nodeById[id];
  return node ? node.kind : null;
}

/// The stable identifier shown beside a member: content digest for artifacts
/// and beliefs, claim id for facts, topic id for topics.
function nodeDigest(node) {
  if (!node) return '';
  if (node.digest) return node.digest;
  if (node.claim_id) return node.claim_id;
  if (node.topic_id) return node.topic_id;
  return String(node.id || '').replace(/^[a-z]+:/, '');
}

/// A one-line preview for a member row. Artifacts and beliefs carry an
/// `excerpt` from the graph API; facts fall back to their reason or claim.
function nodeExcerpt(node) {
  if (!node) return '';
  if (node.excerpt) return node.excerpt;
  if (node.kind === 'fact') {
    if (node.reason_text) return node.reason_text;
    return node.label || '';
  }
  return node.label || '';
}

function radius(node) {
  if (node.kind === 'topic') {
    const total = memberTotal(node);
    return 10 + Math.min(14, Math.sqrt(total + 1) * 3);
  }
  return 4.5;
}

/* ------------------------------------------------------------- boot */

document.addEventListener('DOMContentLoaded', init);

function init() {
  wireCanvas();
  backBtn.addEventListener('click', goBack);
  fitBtn.addEventListener('click', fitView);
  document.addEventListener('keydown', (ev) => {
    if ((ev.key !== 'f' && ev.key !== 'F') || ev.ctrlKey || ev.metaKey || ev.altKey) return;
    const tag = ((ev.target && ev.target.tagName) || '').toLowerCase();
    if (tag === 'input' || tag === 'textarea' || tag === 'select') return;
    if (state.view === 'landing') return;
    ev.preventDefault();
    fitView();
  });
  searchInput.addEventListener('input', () => {
    state.query = searchInput.value.trim().toLowerCase();
    applyFilter();
  });
  window.addEventListener('keydown', onKeyDown);
  loadTrunks();
}

function setView(view) {
  state.view = view;
  landingEl.classList.toggle('hidden', view !== 'landing');
  graphViewEl.classList.toggle('hidden', view === 'landing');
}

function showGraphView() {
  state.view = state.focus ? 'local' : 'trunk';
  landingEl.classList.add('hidden');
  graphViewEl.classList.remove('hidden');
}

/* ------------------------------------------------------------- landing */

async function loadTrunks() {
  try {
    const res = await fetch('/api/trunks');
    const data = await res.json();
    if (!res.ok || data.error) return showError(data.error || 'trunks failed');
    const trunks = (data.trunks || []).sort((a, b) => (b.current - a.current));
    state.trunks = trunks;
    renderLanding(trunks);
    renderRail();
  } catch (err) {
    state.trunks = [];
    renderRail();
    showError('cannot reach the viewer API: ' + err.message);
  }
}

/// The left rail lists every Trunk with its purpose line; the active one is
/// highlighted and each row switches on click (or its number key).
function renderRail() {
  if (!railListEl) return;
  railListEl.innerHTML = '';
  for (const [index, trunk] of state.trunks.entries()) {
    const item = document.createElement('button');
    item.type = 'button';
    item.className = 'rail-trunk' + (trunk.name === state.trunk ? ' current' : '');
    if (trunk.name === state.trunk) item.setAttribute('aria-current', 'true');
    item.setAttribute('data-trunk', trunk.name);
    const key = String(index + 1);
    const detail = trunk.error
      ? '<span class="rail-purpose err">' + escapeHtml(trunk.error) + '</span>'
      : '<span class="rail-purpose">' + escapeHtml(trunk.purpose || 'No purpose line.') + '</span>';
    item.innerHTML =
      '<span class="rail-key">' + escapeHtml(key) + '</span>' +
      '<span class="rail-body">' +
        '<span class="rail-name">' + escapeHtml(trunk.name) + '</span>' +
        detail +
      '</span>';
    item.addEventListener('click', () => switchTrunk(trunk.name));
    railListEl.appendChild(item);
  }
  if (!state.trunks.length) {
    railListEl.innerHTML = '<p class="rail-empty">No Trunks registered.</p>';
  }
}

/// Switch the graph to another Trunk (one keystroke from the rail or 1..n).
async function switchTrunk(name) {
  if (!name) return;
  if (state.view === 'trunk' && state.trunk === name && state.focus === null) return;
  state.trunk = name;
  state.focus = null;
  state.selected = null;
  state.stack = [];
  state.query = '';
  searchInput.value = '';
  showGraphView();
  renderRail();
  await loadGraph('topics', null);
}

let keyBuffer = '';
let keyTimer = null;

function onKeyDown(ev) {
  if (ev.metaKey || ev.ctrlKey || ev.altKey) return;
  const target = ev.target;
  if (target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' ||
      target.tagName === 'SELECT' || target.isContentEditable)) return;
  if (!/^\d$/.test(ev.key) || !state.trunks.length) return;

  // Up to nine Trunks: one key switches immediately. More than nine: buffer
  // digits briefly so every Trunk stays reachable by its number.
  if (state.trunks.length <= 9) {
    const index = Number(ev.key) - 1;
    if (index < 0 || index >= state.trunks.length) return;
    ev.preventDefault();
    switchTrunk(state.trunks[index].name);
    return;
  }

  ev.preventDefault();
  keyBuffer = (keyBuffer === '0' ? '' : keyBuffer) + ev.key;
  clearTimeout(keyTimer);
  const commit = () => {
    const index = Number(keyBuffer) - 1;
    keyBuffer = '';
    if (index >= 0 && index < state.trunks.length) switchTrunk(state.trunks[index].name);
  };
  if (keyBuffer.length >= String(state.trunks.length).length) commit();
  else keyTimer = setTimeout(commit, 650);
}

function renderLanding(trunks) {
  setView('landing');
  state.stack = []; // the landing is the root of the history
  trunkListEl.innerHTML = '';
  for (const trunk of trunks) {
    const card = document.createElement('div');
    card.className = 'trunk';
    if (trunk.error) {
      card.innerHTML =
        '<div class="row"><span class="name">' + escapeHtml(trunk.name) + '</span></div>' +
        '<p class="err">' + escapeHtml(trunk.error) + '</p>';
      trunkListEl.appendChild(card);
      continue;
    }
    const c = trunk.counts || {};
    const counts = [
      [c.topics, 'topic'], [c.artifacts, 'artifact'], [c.beliefs, 'belief'], [c.facts, 'fact'],
    ].filter(([n]) => n).map(([n, label]) => '<b>' + n + '</b> ' + label + (n === 1 ? '' : 's'));
    card.innerHTML =
      '<div class="row">' +
        '<span class="name">' + escapeHtml(trunk.name) + '</span>' +
        (trunk.current ? '<span class="current">current</span>' : '') +
        '<span class="policy">' + escapeHtml(trunk.policy || '') + '</span>' +
      '</div>' +
      (trunk.purpose ? '<p class="purpose">' + escapeHtml(trunk.purpose) + '</p>' : '') +
      '<div class="counts">' + counts.join('<span>·</span>') + '</div>';
    card.addEventListener('click', () => openTrunk(trunk.name));
    trunkListEl.appendChild(card);
  }
  if (!trunks.length) {
    showError('no trunks registered — pass --root or --trunk');
  }
}

/* ------------------------------------------------------------- graph load */

async function openTrunk(trunk) {
  pushHistory();
  state.trunk = trunk;
  state.focus = null;
  state.selected = null;
  showGraphView();
  renderRail();
  await loadGraph('topics', null);
}

async function openTopic(topicId) {
  pushHistory();
  state.focus = topicId;
  showGraphView();
  await loadGraph('all', topicId);
}

/// Remember the view we are leaving so the back button can return to it.
function pushHistory() {
  if (state.view === 'trunk' || state.view === 'local') {
    state.stack.push({ view: state.view, trunk: state.trunk, focus: state.focus });
  }
}

async function loadGraph(scope, focus) {
  const token = ++graphToken;
  state.loading = true;
  statsEl.textContent = 'loading…';
  detailEl.classList.add('empty');
  detailEl.innerHTML = '<p class="placeholder">Select a node to read it.</p>';
  let url = '/api/graph?trunk=' + encodeURIComponent(state.trunk) + '&scope=' + scope + '&full=1';
  if (focus) url += '&focus=' + encodeURIComponent(focus) + '&hops=1';
  try {
    const res = await fetch(url);
    const data = await res.json();
    if (token !== graphToken) return; // a newer load superseded this one
    if (!res.ok || data.error) {
      state.loading = false;
      return showError(data.error || 'graph failed (' + res.status + ')');
    }
    state.policy = data.policy;
    const graph = data.graph || {};
    state.nodes = dedupeById(graph.nodes || []);
    state.edges = graph.edges || [];
    state.nodeById = {};
    for (const node of state.nodes) state.nodeById[node.id] = node;

    state.pos = scope === 'topics'
      ? layeredLayout(state.nodes, state.edges)
      : radialLayout(state.nodes, state.edges, focus);

    state.selected = scope === 'all' ? focus : null;
    render();
    fitView();
    updateCrumbs();
    updateStats(scope);
    updateHint(scope);

    state.loading = false;
    if (token !== graphToken) return;
    if (scope === 'all') await selectNode(focus); // show the topic's members
  } catch (err) {
    if (token !== graphToken) return;
    state.loading = false;
    showError('graph failed: ' + err.message);
  }
}

/* ------------------------------------------------------------- layout */

/// Collapse duplicate node records to one per id (the graph contract already
/// dedupes, but the renderer must never draw the same topic twice).
function dedupeById(nodes) {
  const seen = new Set();
  const out = [];
  for (const node of nodes) {
    if (seen.has(node.id)) continue;
    seen.add(node.id);
    out.push(node);
  }
  return out;
}

function labelCountsOf(nodes) {
  const counts = {};
  for (const node of nodes) {
    const label = node.label || node.id;
    counts[label] = (counts[label] || 0) + 1;
  }
  return counts;
}

function nodeText(node, labelCounts) {
  return truncate(displayLabel(node, labelCounts), 34);
}

/// The layout box for a node: the circle plus the label drawn to its right.
function nodeBox(node, labelCounts) {
  const r = radius(node);
  const textWidth = Math.ceil(nodeText(node, labelCounts).length * 6.4) + 5;
  return {
    radius: r,
    width: r * 2 + textWidth + 14,
    height: Math.max(r * 2, 18),
  };
}

/// Sugiyama-style top-down layout: rank by longest path from the roots, order
/// children to reduce crossings, and assign x/y by barycenter sweeps. dagre does
/// ordering and coordinate assignment; the ranks are computed here and handed
/// over as edge `minlen` (dagre's own longest-path ranker pushes nodes toward
/// sinks, which is not the same assignment). Only subtopic edges drive the
/// hierarchy; see-also stays decorative. A topic with several parents is one
/// graph node, so it is placed once.
function layeredLayout(nodes, edges) {
  const pos = {};
  if (!nodes.length) return pos;
  const labelCounts = labelCountsOf(nodes);
  const boxes = {};
  const ids = new Set();
  for (const node of nodes) {
    if (ids.has(node.id)) continue;
    ids.add(node.id);
    boxes[node.id] = nodeBox(node, labelCounts);
  }

  // The deduped subtopic DAG that drives ranks and edges.
  const dagEdges = [];
  const seenEdges = new Set();
  for (const edge of edges) {
    if (edge.kind !== 'subtopic') continue;
    if (!ids.has(edge.source) || !ids.has(edge.target)) continue;
    if (edge.source === edge.target) continue;
    const key = edge.source + '\u0000' + edge.target;
    if (seenEdges.has(key)) continue;
    seenEdges.add(key);
    dagEdges.push([edge.source, edge.target]);
  }

  // Longest path from the roots: rank(child) = max(rank(parent) + 1), roots 0.
  const children = {};
  const indegree = {};
  for (const id of ids) {
    children[id] = [];
    indegree[id] = 0;
  }
  for (const [source, target] of dagEdges) {
    children[source].push(target);
    indegree[target]++;
  }
  const rank = {};
  for (const id of ids) rank[id] = 0;
  const queue = [...ids].filter((id) => indegree[id] === 0);
  for (let head = 0; head < queue.length; head++) {
    const id = queue[head];
    for (const child of children[id]) {
      rank[child] = Math.max(rank[child], rank[id] + 1);
      if (--indegree[child] === 0) queue.push(child);
    }
  }

  const g = new dagre.graphlib.Graph({ multigraph: false, compound: false });
  g.setGraph({
    rankdir: 'TB',
    ranker: 'network-simplex',
    nodesep: 40,
    ranksep: 64,
    marginx: 24,
    marginy: 24,
  });
  g.setDefaultEdgeLabel(() => ({}));
  for (const id of ids) {
    g.setNode(id, { width: boxes[id].width, height: boxes[id].height });
  }
  for (const [source, target] of dagEdges) {
    // Pin dagre to the computed ranks: with these minimum lengths every edge is
    // tight only at the longest-path assignment, so the layout cannot drift.
    g.setEdge(source, target, { minlen: Math.max(1, rank[target] - rank[source]) });
  }

  dagre.layout(g);
  for (const id of ids) {
    const p = g.node(id);
    const box = boxes[id];
    if (!p) continue;
    // dagre centres the whole box; the rendered circle sits at its left edge
    // with the label to the right, so store the circle centre in `pos`.
    pos[id] = {
      x: p.x - p.width / 2 + box.radius,
      y: p.y,
      width: box.width,
      height: box.height,
    };
  }
  return pos;
}

function radialLayout(nodes, edges, focusId) {
  const pos = {};
  pos[focusId] = { x: 0, y: 0 };

  const members = new Set();
  const topicNeighbors = new Set();
  for (const e of edges) {
    if (e.kind === 'filed' && e.source === focusId) members.add(e.target);
  }
  for (const e of edges) {
    if (e.kind === 'subtopic' || e.kind === 'see_also') {
      if (e.source === focusId && nodeKind(e.target) === 'topic') topicNeighbors.add(e.target);
      if (e.target === focusId && nodeKind(e.source) === 'topic') topicNeighbors.add(e.source);
    }
  }

  const memberIds = [...members].sort((a, b) => nodeLabel(a).localeCompare(nodeLabel(b)));
  const topicIds = [...topicNeighbors].sort((a, b) => nodeLabel(a).localeCompare(nodeLabel(b)));

  ring(memberIds, 230, pos);
  ring(topicIds, 430, pos);
  return pos;
}

function ring(ids, r, pos) {
  const n = ids.length;
  ids.forEach((id, i) => {
    const angle = n > 0 ? (i / n) * Math.PI * 2 - Math.PI / 2 : 0;
    pos[id] = { x: Math.cos(angle) * r, y: Math.sin(angle) * r };
  });
}

/* ------------------------------------------------------------- render */

function render() {
  state.hover = null; // a fresh render starts with no hover emphasis
  edgesLayer.innerHTML = '';
  nodesLayer.innerHTML = '';
  state.edgeEls = [];
  state.nodeEls = {};

  for (const edge of state.edges) {
    const a = state.pos[edge.source];
    const b = state.pos[edge.target];
    if (!a || !b) continue;
    const style = EDGE_STYLE[edge.kind] || EDGE_STYLE.filed;
    const line = el('line', {
      x1: a.x, y1: a.y, x2: b.x, y2: b.y,
      stroke: style.color, 'stroke-width': style.width,
      class: 'edge edge-' + edge.kind,
    });
    if (style.dash) line.setAttribute('stroke-dasharray', style.dash);
    edgesLayer.appendChild(line);
    state.edgeEls.push({ el: line, kind: edge.kind, source: edge.source, target: edge.target });
  }

  // Disambiguate labels only when they collide in this view.
  const labelCounts = labelCountsOf(state.nodes);

  for (const node of state.nodes) {
    const p = state.pos[node.id];
    if (!p) continue;
    const isTopic = node.kind === 'topic';
    const g = el('g', {
      class: 'node ' + node.kind + (node.current === false ? ' superseded' : ''),
      transform: 'translate(' + p.x + ',' + p.y + ')',
    });
    g.setAttribute('data-id', node.id);
    const title = el('title');
    title.textContent = node.kind === 'artifact' && node.source_uri ? node.source_uri : (node.label || node.id);
    g.appendChild(title);
    // Shape carries the hierarchy: topics are hollow rings, items are solid dots.
    const shape = el('circle', {
      class: 'node-shape ' + (isTopic ? 'ring' : 'dot'),
      r: radius(node),
    });
    if (!isTopic) shape.setAttribute('fill', nodeColor(node));
    g.appendChild(shape);
    const text = el('text', { x: radius(node) + 5, y: 1 });
    text.textContent = nodeText(node, labelCounts);
    g.appendChild(text);
    g.addEventListener('pointerenter', () => setHover(node.id));
    g.addEventListener('pointerleave', () => setHover(null));
    nodesLayer.appendChild(g);
    state.nodeEls[node.id] = g;
  }

  applyFilter();
  if (state.selected && state.nodeEls[state.selected]) {
    state.nodeEls[state.selected].classList.add('selected');
  }
}

function setHover(id) {
  if (state.hover === id) return;
  state.hover = id;
  if (!id) {
    // Leaving a node: clear the focus dimming (the kind/filter dimming is a
    // separate class, so this does not disturb an active text filter).
    for (const g of Object.values(state.nodeEls)) g.classList.remove('dim');
    for (const edge of state.edgeEls) edge.el.classList.remove('dim');
    return;
  }
  const neighbors = new Set([id]);
  for (const edge of state.edgeEls) {
    if (edge.source === id) neighbors.add(edge.target);
    if (edge.target === id) neighbors.add(edge.source);
  }
  for (const [nodeId, g] of Object.entries(state.nodeEls)) {
    g.classList.toggle('dim', !neighbors.has(nodeId));
  }
  for (const edge of state.edgeEls) {
    edge.el.classList.toggle('dim', edge.source !== id && edge.target !== id);
  }
}

function applyFilter() {
  const query = state.query;
  for (const node of state.nodes) {
    const g = state.nodeEls[node.id];
    if (!g) continue;
    const match = !query ||
      (node.label || '').toLowerCase().includes(query) ||
      node.id.toLowerCase().includes(query);
    g.classList.toggle('filtered-out', !match);
  }
  for (const edge of state.edgeEls) {
    const out =
      state.nodeEls[edge.source] && state.nodeEls[edge.source].classList.contains('filtered-out') ||
      state.nodeEls[edge.target] && state.nodeEls[edge.target].classList.contains('filtered-out');
    edge.el.classList.toggle('filtered-out', out);
  }
}

function updateNode(id) {
  const g = state.nodeEls[id];
  const p = state.pos[id];
  if (g && p) g.setAttribute('transform', 'translate(' + p.x + ',' + p.y + ')');
}

function updateEdge(edge) {
  const a = state.pos[edge.source];
  const b = state.pos[edge.target];
  if (!a || !b) return;
  edge.el.setAttribute('x1', a.x);
  edge.el.setAttribute('y1', a.y);
  edge.el.setAttribute('x2', b.x);
  edge.el.setAttribute('y2', b.y);
}

/* ------------------------------------------------------------- chrome */

function updateCrumbs() {
  crumbsEl.innerHTML = '';
  const add = (label, onClick, leaf) => {
    if (crumbsEl.childElementCount) {
      const sep = document.createElement('span');
      sep.className = 'sep'; sep.textContent = '/';
      crumbsEl.appendChild(sep);
    }
    const c = document.createElement('span');
    c.className = 'crumb' + (leaf ? ' leaf' : '');
    c.textContent = label;
    if (onClick) c.addEventListener('click', onClick);
    crumbsEl.appendChild(c);
  };
  add('bonsai', () => { backTo('landing'); });
  if (state.trunk) {
    const trunkLabel = state.trunk;
    if (state.view === 'trunk') {
      add(trunkLabel, null, true);
    } else {
      add(trunkLabel, () => openTrunk(state.trunk));
      if (state.focus) add(nodeLabel(state.focus), null, true);
    }
  }
}

function updateStats(scope) {
  if (scope === 'topics') {
    statsEl.textContent = state.nodes.length + ' topics · trunk ' + state.trunk;
  } else {
    const members = state.edges.filter((e) => e.kind === 'filed' && e.source === state.focus).length;
    statsEl.textContent = members + ' members · ' + state.trunk;
  }
}

function updateHint(scope) {
  hintEl.textContent = scope === 'topics'
    ? 'Click a topic to expand it. Drag to pan, scroll to zoom, F to fit. Press 1–9 to switch Trunks.'
    : 'Click a node to read it. Drag to pan, scroll to zoom, F to fit.';
}

function backTo(view) {
  if (view === 'landing') { loadTrunks(); return; }
  if (view === 'trunk') { openTrunk(state.trunk); return; }
}

function goBack() {
  const prev = state.stack.pop();
  if (!prev) { loadTrunks(); return; }
  state.trunk = prev.trunk;
  state.focus = prev.focus;
  state.selected = null;
  showGraphView();
  renderRail();
  if (prev.view === 'trunk') return loadGraph('topics', null);
  return loadGraph('all', prev.focus);
}

/* ------------------------------------------------------------- selection */

async function selectNode(id) {
  if (state.loading) return; // ignore clicks while a graph request is in flight
  const node = state.nodeById[id];
  if (!node) return;

  // Topics navigate: re-center the local graph on them.
  if (node.kind === 'topic' && state.view === 'trunk') {
    return openTopic(id);
  }
  if (node.kind === 'topic' && state.view === 'local' && id !== state.focus) {
    return openTopic(id);
  }

  state.selected = id;
  for (const [nodeId, g] of Object.entries(state.nodeEls)) {
    g.classList.toggle('selected', nodeId === id);
  }
  await renderDetail(node);
}

async function renderDetail(node) {
  const token = ++state.contentToken;
  detailEl.classList.remove('empty');
  detailEl.scrollTop = 0;

  const badges = [
    '<span class="badge kind-' + escapeHtml(node.kind) + '">' + escapeHtml(node.kind) + '</span>',
  ];
  if (node.kind === 'external') {
    if (node.trunk) badges.push('<span class="badge" title="cited Trunk">' + escapeHtml(node.trunk) + '</span>');
    badges.push('<span class="badge ext-status" id="ext-status-badge" hidden></span>');
    badges.push('<span class="badge" id="ext-sens-badge" hidden></span>');
  }
  if (node.artifact_kind) badges.push('<span class="badge">' + escapeHtml(node.artifact_kind) + '</span>');
  if (node.fact_kind) badges.push('<span class="badge">' + escapeHtml(node.fact_kind) + '</span>');
  if (node.standing) badges.push('<span class="badge">' + escapeHtml(node.standing) + '</span>');
  if (node.current === false) badges.push('<span class="badge stale">superseded</span>');
  if (node.missing) badges.push('<span class="badge">missing</span>');

  let body = '';
  if (node.kind === 'topic') body = renderTopicDetail(node);
  else if (node.kind === 'fact') body = renderFactDetail(node);
  else if (node.kind === 'missing') body = '<p class="markdown">(unresolved reference — not live in this fold)</p>';
  else if (node.kind === 'external') body = renderExternalDetail(node);
  else body = '<div class="markdown" id="content-box">loading…</div>';

  detailEl.innerHTML =
    '<h2>' + escapeHtml(node.label || node.id) + '</h2>' +
    '<div class="sub">' + escapeHtml(node.id) + '</div>' +
    '<div class="badges">' + badges.join('') + '</div>' +
    renderNodeMeta(node) +
    body;

  wireDetailLinks();

  if (node.kind === 'artifact' || node.kind === 'belief') {
    try {
      const text = await fetchContent(node.digest);
      if (token !== state.contentToken) return;
      const box = document.getElementById('content-box');
      if (box) box.innerHTML = renderMarkdown(text);
    } catch (err) {
      if (token !== state.contentToken) return;
      const box = document.getElementById('content-box');
      if (box) box.textContent = 'error: ' + err.message;
    }
  } else if (node.kind === 'external') {
    await loadExternalDetail(node, token);
  }
}

function renderExternalDetail(node) {
  return '<div class="external-status" id="ext-status">resolving foreign target…</div>' +
    '<div class="markdown" id="ext-excerpt"></div>' +
    '<div class="markdown" id="content-box"></div>';
}

function externalSensitivityLabel(sensitivity) {
  if (!sensitivity) return null;
  const level = sensitivity.level;
  return level ? 'marked (' + level + ')' : 'marked';
}

// Only the four resolver statuses may enter a CSS class name; anything else
// falls back to a neutral class instead of interpolating data.status.
const EXTERNAL_STATUSES = ['resolved', 'drifted-stale', 'target-dead', 'dangling'];
function externalStatusClass(status) {
  return EXTERNAL_STATUSES.includes(status) ? 'ext-status-' + status : 'ext-status-unknown';
}

/// Resolve a foreign node once per selection. Content is fetched only for a
/// resolved/drifted-stale target, and always from the cited Trunk.
async function loadExternalDetail(node, token) {
  let data;
  try {
    const url = '/api/external?trunk=' + encodeURIComponent(state.trunk) +
      '&source=' + encodeURIComponent(node.trunk) +
      '&digest=' + encodeURIComponent(node.digest);
    const res = await fetch(url);
    let payload = null;
    try { payload = await res.json(); } catch (e) { /* ignore */ }
    if (!res.ok || (payload && payload.error)) {
      throw new Error((payload && payload.error) || ('external resolution failed (' + res.status + ')'));
    }
    data = payload;
  } catch (err) {
    if (token !== state.contentToken) return;
    const statusEl = document.getElementById('ext-status');
    if (statusEl) statusEl.textContent = 'error: ' + err.message;
    return;
  }
  if (token !== state.contentToken) return;
  await applyExternalDetail(node, data, token);
}

async function applyExternalDetail(node, data, token) {
  const statusClass = externalStatusClass(data.status);
  const statusBadge = document.getElementById('ext-status-badge');
  if (statusBadge) {
    statusBadge.hidden = false;
    statusBadge.textContent = data.status;
    statusBadge.className = 'badge ext-status ' + statusClass;
  }
  const sensLabel = externalSensitivityLabel(data.sensitivity);
  if (sensLabel) {
    const sensBadge = document.getElementById('ext-sens-badge');
    if (sensBadge) {
      sensBadge.hidden = false;
      sensBadge.textContent = sensLabel;
    }
  }
  const meta = document.getElementById('detail-meta');
  if (meta) meta.outerHTML = renderNodeMeta(node, data);

  const statusEl = document.getElementById('ext-status');
  if (statusEl) {
    const parts = ['<span class="badge ext-status ' + statusClass + '">' +
      escapeHtml(data.status) + '</span>'];
    if (data.dangling) parts.push(' <span class="mono">' + escapeHtml(data.dangling) + '</span>');
    if (data.detail) parts.push(' — ' + escapeHtml(data.detail));
    if (data.status === 'drifted-stale' && Array.isArray(data.current_heads) && data.current_heads.length > 0) {
      parts.push(' — not the current head in ' + escapeHtml(node.trunk));
    }
    statusEl.innerHTML = parts.join('');
  }
  const excerptEl = document.getElementById('ext-excerpt');
  if (excerptEl && data.excerpt && !data.withdrawn) excerptEl.innerHTML = renderMarkdown(data.excerpt);

  const box = document.getElementById('content-box');
  if (data.withdrawn) {
    if (box) {
      box.innerHTML = '<p>(cross-Trunk target was withdrawn in ' + escapeHtml(node.trunk) + ')</p>';
    }
    return;
  }
  if (data.status !== 'resolved' && data.status !== 'drifted-stale') {
    if (box) {
      const reason = data.detail || data.dangling || data.status;
      box.innerHTML = '<p>(cross-Trunk content unavailable: ' + escapeHtml(reason) + ')</p>';
    }
    return;
  }
  try {
    const text = await fetchContent(node.digest, node.trunk);
    if (token !== state.contentToken) return;
    const current = document.getElementById('content-box');
    if (current) current.innerHTML = renderMarkdown(text);
  } catch (err) {
    if (token !== state.contentToken) return;
    const current = document.getElementById('content-box');
    if (current) current.textContent = 'error: ' + err.message;
  }
}

function renderNodeMeta(node, ext) {
  const rows = [];
  if (node.kind === 'external') {
    if (node.trunk) rows.push(['trunk', node.trunk, false]);
    if (node.digest) rows.push(['digest', node.digest, true]);
    if (ext) {
      if (ext.target_uri) rows.push(['target', ext.target_uri, true]);
      if (ext.current_heads && ext.current_heads.length) {
        rows.push(['current heads', ext.current_heads.join(', '), true]);
      }
      if (ext.detail) rows.push(['detail', ext.detail, false]);
    }
  } else if (node.kind === 'artifact' || node.kind === 'belief') {
    const digest = nodeDigest(node);
    if (digest) rows.push(['digest', digest, true]);
  } else if (node.kind === 'fact') {
    const claimId = node.claim_id || nodeDigest(node);
    if (claimId) rows.push(['claim', claimId, true]);
  }
  if (node.source_uri) rows.push(['source', node.source_uri, true]);
  if (node.author) rows.push(['author', node.author, false]);
  if (node.seq !== undefined && node.seq !== null) rows.push(['seq', String(node.seq), false]);
  if (!rows.length) return '';
  return '<dl class="detail-meta" id="detail-meta">' +
    rows.map(([key, value, mono]) =>
      '<div><dt>' + escapeHtml(key) + '</dt><dd' + (mono ? ' class="mono"' : '') + '>' +
        escapeHtml(value) + '</dd></div>').join('') +
    '</dl>';
}

function renderTopicDetail(node) {
  const parts = [];
  const members = state.edges.filter((e) => e.kind === 'filed' && e.source === node.id);
  const subtopics = state.edges.filter((e) => e.kind === 'subtopic' && e.source === node.id);
  const seeAlso = state.edges.filter((e) => e.kind === 'see_also' && (e.source === node.id || e.target === node.id));

  if (subtopics.length) {
    parts.push('<div class="section-title">Subtopics</div><ul class="member-list">');
    for (const e of subtopics) {
      parts.push(memberRow(e.target));
    }
    parts.push('</ul>');
  }
  if (members.length) {
    parts.push('<div class="section-title">Members</div><ul class="member-list">');
    for (const e of members) parts.push(memberRow(e.target));
    parts.push('</ul>');
  }
  if (seeAlso.length) {
    parts.push('<div class="section-title">See also</div><ul class="member-list">');
    for (const e of seeAlso) {
      const other = e.source === node.id ? e.target : e.source;
      parts.push(memberRow(other));
    }
    parts.push('</ul>');
  }
  if (!subtopics.length && !members.length && !seeAlso.length) {
    parts.push('<p class="markdown">(no members filed under this topic)</p>');
  }
  return parts.join('');
}

function memberRow(id) {
  const n = state.nodeById[id];
  const label = n ? n.label || n.id : id;
  const color = n ? nodeColor(n) : KIND_COLOR.missing;
  const kind = n ? n.kind : 'missing';
  const digest = n ? nodeDigest(n) : String(id).replace(/^[a-z]+:/, '');
  const shortDigest = digest ? truncate(digest, 12) : '';
  const excerpt = n ? nodeExcerpt(n) : '';
  const clickable = n ? 'data-goto="' + escapeHtml(id) + '"' : '';
  const tipLines = [];
  if (n && n.source_uri) tipLines.push(n.source_uri);
  if (digest && digest.length > 12) tipLines.push(digest);
  const tip = tipLines.length ? ' title="' + escapeHtml(tipLines.join('\n')) + '"' : '';
  return '<li class="member">' +
    '<span class="dot" style="background:' + color + '"></span>' +
    '<div class="member-body">' +
      '<div class="member-head">' +
        '<span class="link" ' + clickable + tip + '>' + escapeHtml(label) + '</span>' +
        '<span class="member-kind kind-' + escapeHtml(kind) + '">' + escapeHtml(kind) + '</span>' +
        (shortDigest ? '<span class="digest" title="' + escapeHtml(digest) + '">' +
          escapeHtml(shortDigest) + '</span>' : '') +
      '</div>' +
      (excerpt ? '<p class="excerpt">' + escapeHtml(excerpt) + '</p>' : '') +
    '</div>' +
    '</li>';
}

function renderFactDetail(node) {
  return '<div class="fact-body">' +
    '<span class="claim">' + escapeHtml(node.claim || '') + '</span> = ' +
    escapeHtml(JSON.stringify(node.value)) +
    (node.reason_text ? '<div class="reason">reason: ' + escapeHtml(node.reason_text) + '</div>' : '') +
    '</div>';
}

function wireDetailLinks() {
  for (const link of detailEl.querySelectorAll('[data-goto]')) {
    link.addEventListener('click', () => {
      const target = link.getAttribute('data-goto');
      selectNode(target);
    });
  }
}

async function fetchContent(digest, sourceTrunk) {
  let url = '/api/content?trunk=' + encodeURIComponent(state.trunk) +
    '&digest=' + encodeURIComponent(digest);
  if (sourceTrunk) url += '&source_trunk=' + encodeURIComponent(sourceTrunk);
  const res = await fetch(url);
  if (!res.ok) {
    let message = 'content unavailable (' + res.status + ')';
    try { const body = await res.json(); if (body.error) message = body.error; } catch (e) { /* ignore */ }
    throw new Error(message);
  }
  return await res.text();
}

/* ------------------------------------------------------------- markdown */

function renderMarkdown(src) {
  const lines = String(src).split('\n');
  const out = [];
  let i = 0;
  let listOpen = null;
  let para = [];

  const flushList = () => { if (listOpen) { out.push('</' + listOpen + '>'); listOpen = null; } };
  const flushPara = () => { if (para.length) { out.push('<p>' + para.join(' ') + '</p>'); para = []; } };

  while (i < lines.length) {
    const raw = lines[i];
    const line = raw.replace(/\s+$/, '');
    const trimmed = line.trim();

    // fenced code block
    if (/^```/.test(trimmed)) {
      flushList(); flushPara();
      const code = [];
      i++;
      while (i < lines.length && !/^```/.test(lines[i].trim())) { code.push(lines[i]); i++; }
      i++; // closing fence
      out.push('<pre><code>' + escapeHtml(code.join('\n')) + '</code></pre>');
      continue;
    }
    // heading
    const heading = line.match(/^(#{1,6})\s+(.*)$/);
    if (heading) {
      flushList(); flushPara();
      const level = heading[1].length;
      out.push('<h' + level + '>' + inline(heading[2]) + '</h' + level + '>');
      i++; continue;
    }
    // horizontal rule
    if (/^(-{3,}|\*{3,}|_{3,})$/.test(trimmed)) {
      flushList(); flushPara();
      out.push('<hr>'); i++; continue;
    }
    // blockquote
    if (/^>\s?/.test(line)) {
      flushList(); flushPara();
      const quote = [];
      while (i < lines.length && /^>\s?/.test(lines[i])) {
        quote.push(lines[i].replace(/^>\s?/, '')); i++;
      }
      out.push('<blockquote>' + renderMarkdown(quote.join('\n')) + '</blockquote>');
      continue;
    }
    // unordered list
    if (/^[-*+]\s+/.test(line)) {
      if (listOpen !== 'ul') { flushList(); flushPara(); out.push('<ul>'); listOpen = 'ul'; }
      out.push('<li>' + inline(line.replace(/^[-*+]\s+/, '')) + '</li>');
      i++; continue;
    }
    // ordered list
    if (/^\d+[.)]\s+/.test(line)) {
      if (listOpen !== 'ol') { flushList(); flushPara(); out.push('<ol>'); listOpen = 'ol'; }
      out.push('<li>' + inline(line.replace(/^\d+[.)]\s+/, '')) + '</li>');
      i++; continue;
    }
    // blank line ends a paragraph / list
    if (trimmed === '') { flushList(); flushPara(); i++; continue; }

    flushList();
    para.push(inline(line));
    i++;
  }
  flushList(); flushPara();
  return out.join('\n');
}

function inline(s) {
  let t = escapeHtml(s);
  // Protect inline code spans first so emphasis/link rules cannot reach inside.
  const code = [];
  t = t.replace(/`([^`]+)`/g, (m, c) => {
    code.push('<code>' + c + '</code>');
    return '\u0000' + (code.length - 1) + '\u0000';
  });
  t = t.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
  t = t.replace(/__([^_]+)__/g, '<strong>$1</strong>');
  t = t.replace(/\*([^*\n]+)\*/g, '<em>$1</em>');
  t = t.replace(/(^|[^_\w])_([^_\n]+)_(?!\w)/g, '$1<em>$2</em>');
  t = t.replace(/\[([^\]]+)\]\(([^)\s]+)\)/g, (m, text, url) =>
    /^https?:\/\//i.test(url)
      ? '<a href="' + url + '" target="_blank" rel="noopener">' + text + '</a>'
      : text);
  t = t.replace(/\u0000(\d+)\u0000/g, (m, i) => code[+i]);
  return t;
}

/* ------------------------------------------------------------- view transform */

function applyTransform() {
  viewport.setAttribute('transform', 'translate(' + state.tx + ',' + state.ty + ') scale(' + state.k + ')');
}

function fitView() {
  if (!state.nodes.length) { state.k = 1; state.tx = 0; state.ty = 0; applyTransform(); return; }
  let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
  for (const node of state.nodes) {
    const p = state.pos[node.id];
    if (!p) continue;
    const r = radius(node);
    const left = p.width ? p.x - r : p.x;
    const right = p.width ? p.x - r + p.width : p.x;
    const top = p.height ? p.y - p.height / 2 : p.y;
    const bottom = p.height ? p.y + p.height / 2 : p.y;
    minX = Math.min(minX, left); maxX = Math.max(maxX, right);
    minY = Math.min(minY, top); maxY = Math.max(maxY, bottom);
  }
  if (!Number.isFinite(minX) || !Number.isFinite(minY)) {
    state.k = 1; state.tx = 0; state.ty = 0; applyTransform(); return;
  }
  const pad = 70;
  minX -= pad; minY -= pad; maxX += pad; maxY += pad;
  const rect = svg.getBoundingClientRect();
  const w = Math.max(1, rect.width), h = Math.max(1, rect.height);
  const k = Math.min(w / (maxX - minX), h / (maxY - minY));
  state.k = clamp(k, 0.15, 1.5);
  state.tx = (w - (maxX - minX) * state.k) / 2 - minX * state.k;
  state.ty = (h - (maxY - minY) * state.k) / 2 - minY * state.k;
  applyTransform();
}

function screenToWorld(clientX, clientY) {
  const rect = svg.getBoundingClientRect();
  return {
    x: (clientX - rect.left - state.tx) / state.k,
    y: (clientY - rect.top - state.ty) / state.k,
  };
}

/* ------------------------------------------------------------- interaction */

let drag = null;

function wireCanvas() {
  svg.addEventListener('pointerdown', (ev) => {
    if (ev.button !== 0) return;
    const nodeEl = ev.target.closest && ev.target.closest('.node');
    if (nodeEl) {
      const id = nodeEl.getAttribute('data-id');
      const p = state.pos[id];
      if (!p) return;
      const world = screenToWorld(ev.clientX, ev.clientY);
      drag = { type: 'node', id, ox: world.x, oy: world.y, x0: p.x, y0: p.y, moved: false };
    } else {
      drag = { type: 'pan', ox: ev.clientX, oy: ev.clientY, tx0: state.tx, ty0: state.ty, moved: false };
      canvasWrap.classList.add('panning');
    }
    try { svg.setPointerCapture(ev.pointerId); } catch (e) { /* ignore */ }
    ev.preventDefault();
  });

  svg.addEventListener('pointermove', (ev) => {
    if (!drag) return;
    if (drag.type === 'pan') {
      const dx = ev.clientX - drag.ox;
      const dy = ev.clientY - drag.oy;
      if (Math.abs(dx) + Math.abs(dy) > 2) drag.moved = true;
      state.tx = drag.tx0 + dx;
      state.ty = drag.ty0 + dy;
      applyTransform();
    } else {
      const world = screenToWorld(ev.clientX, ev.clientY);
      const dx = world.x - drag.ox;
      const dy = world.y - drag.oy;
      if (Math.abs(dx) + Math.abs(dy) > 1) drag.moved = true;
      const p = state.pos[drag.id];
      p.x = drag.x0 + dx;
      p.y = drag.y0 + dy;
      updateNode(drag.id);
      for (const edge of state.edgeEls) {
        if (edge.source === drag.id || edge.target === drag.id) updateEdge(edge);
      }
    }
  });

  const endDrag = (ev) => {
    if (!drag) return;
    const wasNode = drag.type === 'node';
    const moved = drag.moved;
    const id = drag.id;
    drag = null;
    canvasWrap.classList.remove('panning');
    try { svg.releasePointerCapture(ev.pointerId); } catch (e) { /* ignore */ }
    if (wasNode && !moved) selectNode(id);
  };
  svg.addEventListener('pointerup', endDrag);
  svg.addEventListener('pointercancel', endDrag);

  svg.addEventListener('wheel', (ev) => {
    ev.preventDefault();
    const rect = svg.getBoundingClientRect();
    const mx = ev.clientX - rect.left;
    const my = ev.clientY - rect.top;
    const factor = Math.exp(-ev.deltaY * 0.0015);
    const k0 = state.k;
    const k = clamp(k0 * factor, 0.1, 6);
    state.tx = mx - (mx - state.tx) * (k / k0);
    state.ty = my - (my - state.ty) * (k / k0);
    state.k = k;
    applyTransform();
  }, { passive: false });
}

function showError(message) {
  if (state.view === 'landing') {
    // The detail panel is inside the (hidden) graph view; surface landing
    // failures where the user can see them.
    trunkListEl.innerHTML = '<div class="error">' + escapeHtml(message) + '</div>';
    return;
  }
  detailEl.classList.remove('empty');
  detailEl.innerHTML = '<div class="error">' + escapeHtml(message) + '</div>';
  statsEl.textContent = '';
}
