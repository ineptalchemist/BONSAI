/* bonsai-viewer — a dependency-free SVG knowledge-graph explorer.
 *
 * Reads the JSON API the Rust binary serves:
 *   GET /api/trunks  -> { trunks: [{name, path, seq, policy, purpose, current}] }
 *   GET /api/graph   -> { trunk, policy, graph: { seq, nodes: [...], edges: [...] } }
 *   GET /api/content -> raw text for an artifact/belief digest
 *
 * Layout is a small force simulation; rendering is plain SVG. No libraries.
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
  filed:       { color: '#4a5058', width: 1.1, dash: null,  arrow: false },
  supports:    { color: '#2e9e5b', width: 1.6, dash: null,  arrow: true  },
  contradicts: { color: '#d04545', width: 1.6, dash: null,  arrow: true  },
  supersedes:  { color: '#e08a3c', width: 1.3, dash: '6 3', arrow: true  },
  cites:       { color: '#3fb6b0', width: 1.2, dash: '2 3', arrow: true  },
};

const state = {
  trunk: null,
  policy: null,
  nodes: [],
  edges: [],
  nodeById: {},
  pos: {},
  degree: {},
  nodeEls: {},
  edgeEls: [],
  selected: null,
  k: 1,
  tx: 0,
  ty: 0,
  filters: { topic: true, artifact: true, belief: true, fact: true, missing: true },
  query: '',
  contentToken: 0,
};

const svg = document.getElementById('graph');
const viewport = document.getElementById('viewport');
const edgesLayer = document.getElementById('edges');
const nodesLayer = document.getElementById('nodes');
const defs = document.getElementById('defs');
const canvasWrap = document.getElementById('canvas-wrap');
const trunkSelect = document.getElementById('trunk-select');
const searchInput = document.getElementById('search');
const statsEl = document.getElementById('stats');
const detailEl = document.getElementById('detail');
const legendEl = document.getElementById('legend');
const kindFiltersEl = document.getElementById('kindfilters');
const hintEl = document.getElementById('hint');

let drag = null;

/* ------------------------------------------------------------- helpers */

function el(tag, attrs = {}) {
  const node = document.createElementNS(SVG_NS, tag);
  for (const [key, value] of Object.entries(attrs)) {
    node.setAttribute(key, value);
  }
  return node;
}

function clamp(v, lo, hi) {
  return v < lo ? lo : v > hi ? hi : v;
}

function escapeHtml(value) {
  return String(value).replace(/[&<>"']/g, (c) => ({
    '&': '&amp;',
    '<': '&lt;',
    '>': '&gt;',
    '"': '&quot;',
    "'": '&#39;',
  }[c]));
}

function truncate(value, limit) {
  const s = String(value);
  return s.length > limit ? s.slice(0, limit - 1) + '…' : s;
}

function nodeColor(node) {
  if (node.kind === 'topic') return KIND_COLOR.topic;
  if (node.kind === 'artifact') return ARTIFACT_COLOR[node.artifact_kind] || KIND_COLOR.artifact;
  if (node.kind === 'belief') return STANDING_COLOR[node.standing] || KIND_COLOR.belief;
  if (node.kind === 'fact') return KIND_COLOR.fact;
  return KIND_COLOR.missing;
}

function radius(node) {
  const degree = state.degree[node.id] || 0;
  const base = node.kind === 'topic' ? 9 : 5;
  return base + Math.min(9, Math.sqrt(degree) * 3);
}

/* ------------------------------------------------------------- boot */

document.addEventListener('DOMContentLoaded', init);

async function init() {
  buildDefs();
  buildLegend();
  buildKindFilters();
  wireCanvas();
  searchInput.addEventListener('input', () => {
    state.query = searchInput.value;
    applyFilters();
  });
  await loadTrunks();
}

function buildDefs() {
  for (const kind of ['subtopic', 'supports', 'contradicts', 'supersedes', 'cites']) {
    const style = EDGE_STYLE[kind];
    const marker = el('marker', {
      id: 'arrow-' + kind,
      viewBox: '0 0 10 10',
      refX: '9',
      refY: '5',
      markerWidth: '6',
      markerHeight: '6',
      orient: 'auto',
      markerUnits: 'strokeWidth',
    });
    marker.appendChild(el('path', { d: 'M0,0 L10,5 L0,10 z', fill: style.color }));
    defs.appendChild(marker);
  }
}

function buildLegend() {
  const nodes = [
    ['topic', KIND_COLOR.topic],
    ['artifact', KIND_COLOR.artifact],
    ['belief', KIND_COLOR.belief],
    ['fact', KIND_COLOR.fact],
  ];
  for (const [label, color] of nodes) {
    const item = document.createElement('span');
    item.className = 'item';
    const swatch = document.createElement('span');
    swatch.className = 'swatch';
    swatch.style.background = color;
    item.appendChild(swatch);
    item.appendChild(document.createTextNode(label));
    legendEl.appendChild(item);
  }
  const edges = [
    ['subtopic', 'solid', EDGE_STYLE.subtopic.color],
    ['see-also', 'dashed', EDGE_STYLE.see_also.color],
    ['supports', 'solid', EDGE_STYLE.supports.color],
    ['contradicts', 'solid', EDGE_STYLE.contradicts.color],
    ['supersedes', 'dashed', EDGE_STYLE.supersedes.color],
    ['cites', 'dashed', EDGE_STYLE.cites.color],
  ];
  for (const [label, style, color] of edges) {
    const item = document.createElement('span');
    item.className = 'item';
    const line = document.createElement('span');
    line.className = 'edge-sample' + (style === 'dashed' ? ' dashed' : '');
    line.style.borderTopColor = color;
    item.appendChild(line);
    item.appendChild(document.createTextNode(label));
    legendEl.appendChild(item);
  }
}

function buildKindFilters() {
  for (const kind of ['topic', 'artifact', 'belief', 'fact', 'missing']) {
    const label = document.createElement('label');
    const cb = document.createElement('input');
    cb.type = 'checkbox';
    cb.checked = true;
    cb.addEventListener('change', () => {
      state.filters[kind] = cb.checked;
      applyFilters();
    });
    label.appendChild(cb);
    label.appendChild(document.createTextNode(kind));
    kindFiltersEl.appendChild(label);
  }
}

/* ------------------------------------------------------------- data */

async function loadTrunks() {
  try {
    const res = await fetch('/api/trunks');
    const data = await res.json();
    if (data.error) {
      showError(data.error);
      return;
    }
    const trunks = data.trunks || [];
    trunkSelect.innerHTML = '';
    for (const trunk of trunks) {
      const opt = document.createElement('option');
      opt.value = trunk.name;
      const suffix =
        trunk.seq != null ? ' · ' + trunk.seq : trunk.error ? ' · unavailable' : '';
      opt.textContent = trunk.name + suffix;
      if (trunk.current) opt.selected = true;
      trunkSelect.appendChild(opt);
    }
    if (!trunks.length) {
      showError('no trunks registered — pass --root or --trunk');
      return;
    }
    const initial = trunkSelect.value || trunks[0].name;
    trunkSelect.value = initial;
    trunkSelect.addEventListener('change', () => loadGraph(trunkSelect.value));
    await loadGraph(initial);
  } catch (err) {
    showError('cannot reach the viewer API: ' + err.message);
  }
}

async function loadGraph(trunk) {
  statsEl.textContent = 'loading…';
  try {
    const res = await fetch('/api/graph?trunk=' + encodeURIComponent(trunk) + '&full=1');
    const data = await res.json();
    if (!res.ok || data.error) {
      showError(data.error || 'graph request failed (' + res.status + ')');
      return;
    }
    state.trunk = data.trunk;
    state.policy = data.policy;
    const graph = data.graph || {};
    state.nodes = graph.nodes || [];
    state.edges = graph.edges || [];
    state.nodeById = {};
    for (const node of state.nodes) state.nodeById[node.id] = node;
    state.degree = computeDegrees();
    state.pos = computeLayout(state.nodes, state.edges);
    state.selected = null;

    detailEl.classList.add('empty');
    detailEl.innerHTML =
      '<p class="placeholder">Select a node to see its content, evidence, and lineage.</p>';

    render();
    fitView();
    updateStats();
    hintEl.style.display = '';
  } catch (err) {
    showError('graph failed: ' + err.message);
  }
}

function computeDegrees() {
  const degree = {};
  for (const node of state.nodes) degree[node.id] = 0;
  for (const edge of state.edges) {
    if (degree[edge.source] != null) degree[edge.source]++;
    if (degree[edge.target] != null) degree[edge.target]++;
  }
  return degree;
}

/* ------------------------------------------------------------- layout */

function computeLayout(nodes, edges) {
  const W = 1400;
  const H = 1000;
  const pos = {};
  const n = nodes.length;
  nodes.forEach((node, i) => {
    const angle = (i / Math.max(1, n)) * Math.PI * 2;
    const r = Math.min(W, H) * 0.36;
    pos[node.id] = {
      x: W / 2 + Math.cos(angle) * r,
      y: H / 2 + Math.sin(angle) * r,
    };
  });
  if (n === 0) return pos;

  // Force layout is O(n^2); for very large trunks fall back to a deterministic
  // golden-angle spiral so the tab stays responsive (edges still draw fine).
  if (n > 800) {
    const maxR = Math.min(W, H) * 0.46;
    nodes.forEach((node, i) => {
      const angle = i * 2.399963229728653;
      const r = Math.sqrt((i + 0.5) / n) * maxR;
      pos[node.id] = {
        x: W / 2 + Math.cos(angle) * r,
        y: H / 2 + Math.sin(angle) * r,
      };
    });
    return pos;
  }

  const idx = {};
  nodes.forEach((node, i) => (idx[node.id] = i));
  const springs = edges.filter(
    (e) => pos[e.source] && pos[e.target] && e.source !== e.target
  );

  const iterations = n > 600 ? 90 : n > 300 ? 150 : 260;
  for (let it = 0; it < iterations; it++) {
    const dispX = new Float64Array(n);
    const dispY = new Float64Array(n);

    // Repulsion between all pairs (fine for a knowledge graph).
    for (let i = 0; i < n; i++) {
      const pi = pos[nodes[i].id];
      for (let j = i + 1; j < n; j++) {
        const pj = pos[nodes[j].id];
        let dx = pi.x - pj.x;
        let dy = pi.y - pj.y;
        let d2 = dx * dx + dy * dy;
        if (d2 < 0.01) {
          const angle = i * 2.399963 + j * 0.5;
          dx = Math.cos(angle) * 0.1;
          dy = Math.sin(angle) * 0.1;
          d2 = 0.02;
        }
        const d = Math.sqrt(d2);
        const force = 9000 / d2;
        const ux = dx / d;
        const uy = dy / d;
        dispX[i] += ux * force;
        dispY[i] += uy * force;
        dispX[j] -= ux * force;
        dispY[j] -= uy * force;
      }
    }

    // Springs along edges.
    for (const edge of springs) {
      const i = idx[edge.source];
      const j = idx[edge.target];
      const a = pos[edge.source];
      const b = pos[edge.target];
      const dx = b.x - a.x;
      const dy = b.y - a.y;
      const d = Math.sqrt(dx * dx + dy * dy) + 0.001;
      const desired = edge.kind === 'filed' ? 110 : 150;
      const force = 0.02 * (d - desired);
      const ux = dx / d;
      const uy = dy / d;
      dispX[i] += ux * force;
      dispY[i] += uy * force;
      dispX[j] -= ux * force;
      dispY[j] -= uy * force;
    }

    // Integrate with cooling and a gentle pull to the centre.
    const cool = 1 - it / iterations;
    for (let i = 0; i < n; i++) {
      const p = pos[nodes[i].id];
      dispX[i] += (W / 2 - p.x) * 0.0008;
      dispY[i] += (H / 2 - p.y) * 0.0008;
      p.x = clamp(p.x + clamp(dispX[i] * 0.6 * cool, -60, 60), 30, W - 30);
      p.y = clamp(p.y + clamp(dispY[i] * 0.6 * cool, -60, 60), 30, H - 30);
    }
  }
  return pos;
}

/* ------------------------------------------------------------- render */

function render() {
  edgesLayer.innerHTML = '';
  nodesLayer.innerHTML = '';
  state.nodeEls = {};
  state.edgeEls = [];

  for (const edge of state.edges) {
    const a = state.pos[edge.source];
    const b = state.pos[edge.target];
    if (!a || !b) continue;
    const style = EDGE_STYLE[edge.kind] || EDGE_STYLE.filed;
    const line = el('line', {
      x1: a.x,
      y1: a.y,
      x2: b.x,
      y2: b.y,
      stroke: style.color,
      'stroke-width': style.width,
      class: 'edge edge-' + edge.kind,
    });
    if (style.dash) line.setAttribute('stroke-dasharray', style.dash);
    if (style.arrow) line.setAttribute('marker-end', 'url(#arrow-' + edge.kind + ')');
    edgesLayer.appendChild(line);
    state.edgeEls.push({ el: line, source: edge.source, target: edge.target, kind: edge.kind });
  }

  for (const node of state.nodes) {
    const p = state.pos[node.id];
    if (!p) continue;
    const g = el('g', {
      class:
        'node ' + node.kind + (node.current === false ? ' superseded' : ''),
      transform: 'translate(' + p.x + ',' + p.y + ')',
    });
    g.setAttribute('data-id', node.id);
    const r = radius(node);
    // `<title>` should be the first child so browsers use it as the tooltip.
    const title = el('title');
    title.textContent = node.label || node.id;
    g.appendChild(title);
    g.appendChild(el('circle', { r: r, fill: nodeColor(node) }));
    const text = el('text', { x: r + 5, y: 1 });
    text.textContent = truncate(node.label || node.id, 34);
    g.appendChild(text);
    nodesLayer.appendChild(g);
    state.nodeEls[node.id] = g;
  }

  applyFilters();
  if (state.selected && state.nodeEls[state.selected]) {
    state.nodeEls[state.selected].classList.add('selected');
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

function applyFilters() {
  const query = state.query.trim().toLowerCase();
  for (const node of state.nodes) {
    const g = state.nodeEls[node.id];
    if (!g) continue;
    const kindOk = state.filters[node.kind] !== false;
    const textOk =
      !query ||
      (node.label || '').toLowerCase().includes(query) ||
      node.id.toLowerCase().includes(query);
    g.classList.toggle('hidden', !kindOk);
    g.classList.toggle('dimmed', kindOk && !textOk);
  }
  for (const edge of state.edgeEls) {
    const sourceKind = state.nodeById[edge.source] && state.nodeById[edge.source].kind;
    const targetKind = state.nodeById[edge.target] && state.nodeById[edge.target].kind;
    const hide =
      state.filters[sourceKind] === false || state.filters[targetKind] === false;
    edge.el.style.display = hide ? 'none' : '';
  }
}

function updateStats() {
  const counts = {};
  for (const node of state.nodes) counts[node.kind] = (counts[node.kind] || 0) + 1;
  const parts = [];
  for (const kind of ['topic', 'artifact', 'belief', 'fact', 'missing']) {
    if (!counts[kind]) continue;
    parts.push(counts[kind] + ' ' + kind + (counts[kind] === 1 ? '' : 's'));
  }
  const trunk = state.trunk ? ' · trunk ' + state.trunk : '';
  const policy = state.policy ? ' · ' + state.policy : '';
  statsEl.textContent = parts.join(' · ') + trunk + policy;
}

/* ------------------------------------------------------------- view transform */

function applyTransform() {
  viewport.setAttribute(
    'transform',
    'translate(' + state.tx + ',' + state.ty + ') scale(' + state.k + ')'
  );
}

function fitView() {
  if (!state.nodes.length) {
    state.k = 1;
    state.tx = 0;
    state.ty = 0;
    applyTransform();
    return;
  }
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const node of state.nodes) {
    const p = state.pos[node.id];
    minX = Math.min(minX, p.x);
    maxX = Math.max(maxX, p.x);
    minY = Math.min(minY, p.y);
    maxY = Math.max(maxY, p.y);
  }
  const pad = 60;
  minX -= pad;
  minY -= pad;
  maxX += pad;
  maxY += pad;
  const rect = svg.getBoundingClientRect();
  const w = Math.max(1, rect.width);
  const h = Math.max(1, rect.height);
  if (w < 10 || h < 10) {
    state.k = 1;
    state.tx = 0;
    state.ty = 0;
    applyTransform();
    return;
  }
  const k = Math.min(w / (maxX - minX), h / (maxY - minY));
  state.k = clamp(k, 0.1, 2.5);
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

function wireCanvas() {
  svg.addEventListener('pointerdown', (ev) => {
    if (ev.button !== 0) return;
    const nodeEl = ev.target.closest && ev.target.closest('.node');
    if (nodeEl) {
      const id = nodeEl.getAttribute('data-id');
      const p = state.pos[id];
      if (!p) return;
      const world = screenToWorld(ev.clientX, ev.clientY);
      drag = {
        type: 'node',
        id,
        ox: world.x,
        oy: world.y,
        x0: p.x,
        y0: p.y,
        moved: false,
      };
    } else {
      drag = {
        type: 'pan',
        ox: ev.clientX,
        oy: ev.clientY,
        tx0: state.tx,
        ty0: state.ty,
        moved: false,
      };
      canvasWrap.classList.add('panning');
    }
    try {
      svg.setPointerCapture(ev.pointerId);
    } catch (e) {
      /* ignore */
    }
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
    try {
      svg.releasePointerCapture(ev.pointerId);
    } catch (e) {
      /* ignore */
    }
    if (wasNode && !moved) selectNode(id);
  };
  svg.addEventListener('pointerup', endDrag);
  svg.addEventListener('pointercancel', endDrag);

  svg.addEventListener(
    'wheel',
    (ev) => {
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
    },
    { passive: false }
  );
}

function focusNode(id) {
  const p = state.pos[id];
  if (!p) return;
  const rect = svg.getBoundingClientRect();
  state.tx = rect.width / 2 - p.x * state.k;
  state.ty = rect.height / 2 - p.y * state.k;
  applyTransform();
}

/* ------------------------------------------------------------- detail panel */

async function selectNode(id) {
  state.selected = id;
  for (const [nodeId, g] of Object.entries(state.nodeEls)) {
    g.classList.toggle('selected', nodeId === id);
  }
  const node = state.nodeById[id];
  if (!node) return;
  await renderDetail(node);
}

function metaRows(node) {
  const rows = [['id', node.id]];
  if (node.seq != null) rows.push(['seq', String(node.seq)]);
  if (node.author) rows.push(['author', node.author]);
  if (node.kind === 'topic') {
    if (node.name && node.name !== node.label) rows.push(['name', node.name]);
    if (node.subtopics && node.subtopics.length) rows.push(['subtopics', node.subtopics.join(', ')]);
    if (node.see_also && node.see_also.length) rows.push(['see also', node.see_also.join(', ')]);
  } else if (node.kind === 'artifact') {
    if (node.source_uri) rows.push(['source', node.source_uri]);
    if (node.mime) rows.push(['mime', node.mime]);
  } else if (node.kind === 'belief') {
    if (node.standing) rows.push(['standing', node.standing]);
    if (node.scarred_by) rows.push(['scarred by', node.scarred_by]);
  } else if (node.kind === 'fact') {
    if (node.claim) rows.push(['claim', node.claim]);
    if (node.value != null) rows.push(['value', JSON.stringify(node.value)]);
    if (node.reason_text) rows.push(['reason', node.reason_text]);
  }
  return rows;
}

async function renderDetail(node) {
  const token = ++state.contentToken;
  detailEl.classList.remove('empty');

  const parts = [];
  parts.push('<h2>' + escapeHtml(node.label || node.id) + '</h2>');
  parts.push('<div class="badges">');
  parts.push('<span class="badge kind-' + escapeHtml(node.kind) + '">' + escapeHtml(node.kind) + '</span>');
  if (node.artifact_kind) parts.push('<span class="badge">' + escapeHtml(node.artifact_kind) + '</span>');
  if (node.fact_kind) parts.push('<span class="badge">' + escapeHtml(node.fact_kind) + '</span>');
  if (node.standing) parts.push('<span class="badge">' + escapeHtml(node.standing) + '</span>');
  if (node.current === false) parts.push('<span class="badge stale">superseded</span>');
  if (node.sensitivity) parts.push('<span class="badge">sensitive: ' + escapeHtml(node.sensitivity) + '</span>');
  if (node.missing) parts.push('<span class="badge">missing</span>');
  parts.push('</div>');

  parts.push('<dl>');
  for (const [key, value] of metaRows(node)) {
    parts.push('<dt>' + escapeHtml(key) + '</dt><dd>' + escapeHtml(value) + '</dd>');
  }
  parts.push('</dl>');

  const incident = state.edges.filter(
    (e) => e.source === node.id || e.target === node.id
  );
  if (incident.length) {
    parts.push('<h3>Connections</h3><ul class="edge-list">');
    for (const edge of incident) {
      const outgoing = edge.source === node.id;
      const otherId = outgoing ? edge.target : edge.source;
      const than = state.nodeById[otherId];
      const label = than ? than.label || than.id : otherId;
      parts.push(
        '<li><span class="rel">' + escapeHtml(edge.kind) + '</span>' +
          '<span class="arrow">' + (outgoing ? '→' : '←') + '</span>' +
          '<a data-goto="' + escapeHtml(otherId) + '">' + escapeHtml(label) + '</a></li>'
      );
    }
    parts.push('</ul>');
  }

  parts.push('<h3>Content</h3>');
  let body;
  if (node.kind === 'fact') {
    body = node.claim + ' = ' + JSON.stringify(node.value);
    if (node.reason_text) body += '\n\nreason: ' + node.reason_text;
  } else if (node.kind === 'topic') {
    body = '(topic node — see Connections)';
  } else if (node.kind === 'missing') {
    body = '(unresolved reference — the target is not live in this fold)';
  } else {
    body = 'loading…';
  }
  parts.push('<pre id="content-box">' + escapeHtml(body) + '</pre>');

  detailEl.innerHTML = parts.join('');

  for (const link of detailEl.querySelectorAll('a[data-goto]')) {
    link.addEventListener('click', () => {
      const target = link.getAttribute('data-goto');
      selectNode(target);
      focusNode(target);
    });
  }

  if (node.kind === 'artifact' || node.kind === 'belief') {
    try {
      const text = await fetchContent(node.digest);
      if (token !== state.contentToken) return; // a newer selection won
      const box = document.getElementById('content-box');
      if (box) box.textContent = text;
    } catch (err) {
      if (token !== state.contentToken) return;
      const box = document.getElementById('content-box');
      if (box) box.textContent = 'error: ' + err.message;
    }
  }
}

async function fetchContent(digest) {
  const url =
    '/api/content?trunk=' +
    encodeURIComponent(state.trunk) +
    '&digest=' +
    encodeURIComponent(digest);
  const res = await fetch(url);
  if (!res.ok) {
    let message = 'content unavailable (' + res.status + ')';
    try {
      const body = await res.json();
      if (body.error) message = body.error;
    } catch (e) {
      /* ignore */
    }
    throw new Error(message);
  }
  return await res.text();
}

function showError(message) {
  detailEl.classList.remove('empty');
  detailEl.innerHTML = '<div class="error">' + escapeHtml(message) + '</div>';
  statsEl.textContent = '';
}
