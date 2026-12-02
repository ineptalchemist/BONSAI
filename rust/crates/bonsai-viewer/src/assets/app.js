/* bonsai-viewer — a dependency-free explorer over the bonsai knowledge graph.
 *
 * Flow: Trunk landing -> a topic-DAG graph of one Trunk -> click a topic to
 * fan out its members (a "local graph") -> click a member to read it. The
 * topic DAG is laid out as a layered tree; the local view is a radial fan.
 * Pan/zoom/drag and Obsidian-style hover focus come free with plain SVG.
 *
 * JSON API:
 *   GET /api/trunks   -> { trunks: [{name, seq, policy, counts, purpose, current}] }
 *   GET /api/graph?trunk=…&scope=topics                       -> topic DAG
 *   GET /api/graph?trunk=…&focus=topic:X&hops=1               -> local fan
 *   GET /api/content?trunk=…&digest=…                         -> raw note text
 */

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
  missing: '#7a7f88',
};

const EDGE_STYLE = {
  subtopic:    { color: '#6d747f', width: 1.6, dash: null,  arrow: true  },
  see_also:    { color: '#6d747f', width: 1.2, dash: '5 4', arrow: false },
  filed:       { color: '#3a4048', width: 1.0, dash: null,  arrow: false },
  supports:    { color: '#2e9e5b', width: 1.6, dash: null,  arrow: true  },
  contradicts: { color: '#d04545', width: 1.6, dash: null,  arrow: true  },
  supersedes:  { color: '#e08a3c', width: 1.3, dash: '6 3', arrow: true  },
  cites:       { color: '#3fb6b0', width: 1.2, dash: '2 3', arrow: true  },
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
};

let graphToken = 0;           // increments each loadGraph; stale responses bail

const svg = document.getElementById('graph');
const viewport = document.getElementById('viewport');
const edgesLayer = document.getElementById('edges');
const nodesLayer = document.getElementById('nodes');
const defs = document.getElementById('defs');
const canvasWrap = document.getElementById('canvas-wrap');
const landingEl = document.getElementById('landing');
const graphViewEl = document.getElementById('graphview');
const trunkListEl = document.getElementById('trunk-list');
const backBtn = document.getElementById('back');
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

function radius(node) {
  if (node.kind === 'topic') {
    const total = memberTotal(node);
    return 10 + Math.min(14, Math.sqrt(total + 1) * 3);
  }
  return 6;
}

/* ------------------------------------------------------------- boot */

document.addEventListener('DOMContentLoaded', init);

function init() {
  buildDefs();
  wireCanvas();
  backBtn.addEventListener('click', goBack);
  searchInput.addEventListener('input', () => {
    state.query = searchInput.value.trim().toLowerCase();
    applyFilter();
  });
  loadTrunks();
}

function buildDefs() {
  for (const [kind, style] of Object.entries(EDGE_STYLE)) {
    if (!style.arrow) continue;
    const marker = el('marker', {
      id: 'arrow-' + kind,
      viewBox: '0 0 10 10',
      refX: '9', refY: '5',
      markerWidth: '6', markerHeight: '6',
      orient: 'auto', markerUnits: 'strokeWidth',
    });
    marker.appendChild(el('path', { d: 'M0,0 L10,5 L0,10 z', fill: style.color }));
    defs.appendChild(marker);
  }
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
    renderLanding(trunks);
  } catch (err) {
    showError('cannot reach the viewer API: ' + err.message);
  }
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
    state.nodes = graph.nodes || [];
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

function layeredLayout(nodes, edges) {
  const idSet = new Set(nodes.map((n) => n.id));
  const children = {};
  const parents = {};
  nodes.forEach((n) => { children[n.id] = []; parents[n.id] = 0; });
  for (const e of edges) {
    if (e.kind === 'subtopic' && idSet.has(e.source) && idSet.has(e.target)) {
      children[e.source].push(e.target);
      parents[e.target]++;
    }
  }

  const depth = {};
  const visit = (id, seen) => {
    if (depth[id] !== undefined) return depth[id];
    if (seen.has(id)) return 0; // DAG cycle guard
    seen.add(id);
    let d = 0;
    for (const c of children[id]) d = Math.max(d, visit(c, seen) + 1);
    seen.delete(id);
    depth[id] = d;
    return d;
  };
  nodes.forEach((n) => visit(n.id, new Set()));

  const byDepth = {};
  nodes.forEach((n) => { (byDepth[depth[n.id]] ||= []).push(n.id); });
  const levels = Object.keys(byDepth).map(Number).sort((a, b) => a - b);

  const pos = {};
  const W = 240, H = 300;
  for (const level of levels) {
    const ids = byDepth[level].sort((a, b) =>
      (memberTotal(state.nodeById[b]) - memberTotal(state.nodeById[a])) ||
      nodeLabel(a).localeCompare(nodeLabel(b)));
    const y0 = -((ids.length - 1) * H) / 2;
    ids.forEach((id, i) => { pos[id] = { x: level * W, y: y0 + i * H }; });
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
    if (style.arrow) line.setAttribute('marker-end', 'url(#arrow-' + edge.kind + ')');
    edgesLayer.appendChild(line);
    state.edgeEls.push({ el: line, kind: edge.kind, source: edge.source, target: edge.target });
  }

  // Disambiguate labels only when they collide in this view.
  const labelCounts = {};
  for (const n of state.nodes) {
    const l = n.label || n.id;
    labelCounts[l] = (labelCounts[l] || 0) + 1;
  }

  for (const node of state.nodes) {
    const p = state.pos[node.id];
    if (!p) continue;
    const g = el('g', {
      class: 'node ' + node.kind + (node.current === false ? ' superseded' : ''),
      transform: 'translate(' + p.x + ',' + p.y + ')',
    });
    g.setAttribute('data-id', node.id);
    const title = el('title');
    title.textContent = node.kind === 'artifact' && node.source_uri ? node.source_uri : (node.label || node.id);
    g.appendChild(title);
    g.appendChild(el('circle', { r: radius(node), fill: nodeColor(node) }));
    const text = el('text', { x: radius(node) + 5, y: 1 });
    text.textContent = truncate(displayLabel(node, labelCounts), 34);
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
    ? 'Click a topic to see what is filed under it.'
    : 'Click a node to read it. Drag to pan, scroll to zoom.';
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

  const badges = [
    '<span class="badge kind-' + escapeHtml(node.kind) + '">' + escapeHtml(node.kind) + '</span>',
  ];
  if (node.artifact_kind) badges.push('<span class="badge">' + escapeHtml(node.artifact_kind) + '</span>');
  if (node.fact_kind) badges.push('<span class="badge">' + escapeHtml(node.fact_kind) + '</span>');
  if (node.standing) badges.push('<span class="badge">' + escapeHtml(node.standing) + '</span>');
  if (node.current === false) badges.push('<span class="badge stale">superseded</span>');
  if (node.missing) badges.push('<span class="badge">missing</span>');

  let body = '';
  if (node.kind === 'topic') body = renderTopicDetail(node);
  else if (node.kind === 'fact') body = renderFactDetail(node);
  else if (node.kind === 'missing') body = '<p class="markdown">(unresolved reference — not live in this fold)</p>';
  else body = '<div class="markdown" id="content-box">loading…</div>';

  detailEl.innerHTML =
    '<h2>' + escapeHtml(node.label || node.id) + '</h2>' +
    '<div class="sub">' + escapeHtml(node.id) + '</div>' +
    '<div class="badges">' + badges.join('') + '</div>' +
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
  }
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
  const meta = n && n.kind !== 'topic' ? n.kind : '';
  const clickable = n ? 'data-goto="' + escapeHtml(id) + '"' : '';
  const tip = n && n.source_uri ? ' title="' + escapeHtml(n.source_uri) + '"' : '';
  return '<li><span class="dot" style="background:' + color + '"></span>' +
    '<span class="link" ' + clickable + tip + '>' + escapeHtml(label) + '</span>' +
    (meta ? '<span class="meta">' + escapeHtml(meta) + '</span>' : '') +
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

async function fetchContent(digest) {
  const url = '/api/content?trunk=' + encodeURIComponent(state.trunk) +
    '&digest=' + encodeURIComponent(digest);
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
    minX = Math.min(minX, p.x); maxX = Math.max(maxX, p.x);
    minY = Math.min(minY, p.y); maxY = Math.max(maxY, p.y);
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
