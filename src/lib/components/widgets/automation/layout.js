import dagre from '@dagrejs/dagre'

const NODE_WIDTH = 220
const NODE_SIZES = {
  automation_StartEvent:      { width: NODE_WIDTH, height: 50 },
  automation_TimerStartEvent: { width: NODE_WIDTH, height: 50 },
  automation_EndEvent:        { width: NODE_WIDTH, height: 50 },
  automation_AgentTask:       { width: NODE_WIDTH, height: 55 },
  automation_CodeTask:        { width: NODE_WIDTH, height: 55 },
  automation_ScriptTask:      { width: NODE_WIDTH, height: 55 },
  automation_RequestTask:     { width: NODE_WIDTH, height: 55 },
  automation_UserTask:        { width: NODE_WIDTH, height: 68 },
  automation_Gateway:         { width: NODE_WIDTH, height: 55 },
  automation_SubProcess:      { width: NODE_WIDTH, height: 60 },
  automation_NOVAMessageTask: { width: NODE_WIDTH, height: 55 },
}

const STATUS_BADGE_HEIGHT = 30
const RANKSEP = 320
const OUTPUT_HANDLE_SPACING = 26

function subProcessExtraHeight(node) {
  return (node.data?.outputClasses?.length ?? 0) > 1
    ? (node.data.outputClasses.length - 1) * OUTPUT_HANDLE_SPACING
    : 0
}

export function getNodeLayoutSize(node) {
  const base = NODE_SIZES[node.data?.nodeType] ?? { width: 170, height: 55 }
  return {
    width: base.width,
    height: base.height + subProcessExtraHeight(node) + STATUS_BADGE_HEIGHT,
  }
}

function findBackEdges(nodes, edges) {
  const adj = new Map(nodes.map(n => [n.id, []]))
  const inDegree = new Map(nodes.map(n => [n.id, 0]))
  for (const e of edges) {
    adj.get(e.source)?.push(e.target)
    inDegree.set(e.target, (inDegree.get(e.target) ?? 0) + 1)
  }
  const visited = new Set()
  const inStack = new Set()
  const backEdges = new Set()
  function dfs(id) {
    visited.add(id)
    inStack.add(id)
    for (const neighbor of (adj.get(id) ?? [])) {
      if (!visited.has(neighbor)) dfs(neighbor)
      else if (inStack.has(neighbor)) backEdges.add(`${id}->${neighbor}`)
    }
    inStack.delete(id)
  }
  // Start from source nodes first so DFS follows the natural flow direction.
  // This prevents forward edges from being misclassified as back-edges when
  // a downstream node (e.g. Gateway) appears before its predecessors in the array.
  for (const { id } of nodes) {
    if (inDegree.get(id) === 0 && !visited.has(id)) dfs(id)
  }
  for (const { id } of nodes) {
    if (!visited.has(id)) dfs(id)
  }
  return backEdges
}

export function applyDagreLayout(nodes, edges, direction = 'LR') {
  const backEdges = findBackEdges(nodes, edges)
  const layoutEdges = edges.filter(e => !backEdges.has(`${e.source}->${e.target}`))

  const g = new dagre.graphlib.Graph()
  g.setGraph({ rankdir: direction, ranksep: RANKSEP, nodesep: 35, marginx: 40, marginy: 40 })
  g.setDefaultEdgeLabel(() => ({}))

  for (const node of nodes) {
    g.setNode(node.id, getNodeLayoutSize(node))
  }
  for (const edge of layoutEdges) {
    g.setEdge(edge.source, edge.target)
  }

  dagre.layout(g)

  return nodes.map(node => {
    const size = getNodeLayoutSize(node)
    const totalHeight = size.height
    const { x, y } = g.node(node.id)
    return { ...node, position: { x: x - size.width / 2, y: y - totalHeight / 2 } }
  })
}

// Include rendered paths and edge labels; padding also protects stroke and markers.
export function flowContentBounds(nodes, renderedBounds = [], padding = 64) {
  const rects = nodes.map(node => ({ x: node.position.x, y: node.position.y, ...getNodeLayoutSize(node) })).concat(renderedBounds);
  if (!rects.length) return { x: 0, y: 0, width: 600, height: 600 };
  const minX = Math.min(0, ...rects.map(rect => rect.x - padding));
  const minY = Math.min(0, ...rects.map(rect => rect.y - padding));
  const maxX = Math.max(...rects.map(rect => rect.x + rect.width + padding));
  const maxY = Math.max(...rects.map(rect => rect.y + rect.height + padding));
  return { x: -minX, y: -minY, width: Math.max(600, maxX - minX), height: Math.max(600, maxY - minY) };
}

// Convert a rendered HTML label from screen pixels to unscaled flow coordinates.
export function screenRectToFlow(rect, panelRect, scaleX, scaleY, viewport) {
  return {
    x: (rect.left - panelRect.left) / scaleX - viewport.x,
    y: (rect.top - panelRect.top) / scaleY - viewport.y,
    width: rect.width / scaleX,
    height: rect.height / scaleY,
  };
}

export function measureRenderedFlow(element, viewport) {
  const bounds = []
        for (const item of element.querySelectorAll('.svelte-flow__edge-path, .svelte-flow__edge-text')) {
          try {
            const rect = item.getBBox()
            const svg = item.ownerSVGElement
            const rootMatrix = svg?.getScreenCTM()
            const matrix = item.getScreenCTM()
            if (!rootMatrix || !matrix || !(rect.width || rect.height)) continue
            const relative = rootMatrix.inverse().multiply(matrix)
            const points = [[rect.x, rect.y], [rect.x + rect.width, rect.y], [rect.x, rect.y + rect.height], [rect.x + rect.width, rect.y + rect.height]].map(([x, y]) => new DOMPoint(x, y).matrixTransform(relative))
            const xs = points.map(point => point.x - viewport.x), ys = points.map(point => point.y - viewport.y)
            bounds.push({ x: Math.min(...xs), y: Math.min(...ys), width: Math.max(...xs) - Math.min(...xs), height: Math.max(...ys) - Math.min(...ys) })
          } catch { /* SVG may not yet be measurable. */ }
        }
        const panelRect = element.getBoundingClientRect()
        const scaleX = panelRect.width / element.offsetWidth, scaleY = panelRect.height / element.offsetHeight
        if (scaleX > 0 && scaleY > 0) {
          for (const item of element.querySelectorAll('.svelte-flow__edge-textwrapper')) {
            const rect = item.getBoundingClientRect()
            if (rect.width && rect.height) bounds.push(screenRectToFlow(rect, panelRect, scaleX, scaleY, viewport))
          }
        }
  return bounds;
}
