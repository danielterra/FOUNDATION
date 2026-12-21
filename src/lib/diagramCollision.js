// Plan a rightward reflow of rigid rectangles. The source stays anchored.
export function planDiagramReflow(rectangles, sourceId, gap = 24) {
  const next = new Map(rectangles.map(r => [r.id, { ...r }]));
  if (!next.has(sourceId)) return new Map();
  const queue = [sourceId];
  const changed = new Map();
  while (queue.length) {
    const a = next.get(queue.shift());
    for (const b of next.values()) {
      if (b.id === sourceId || b.id === a.id) continue;
      if (a.x < b.x + b.width + gap && a.x + a.width + gap > b.x && a.y < b.y + b.height + gap && a.y + a.height + gap > b.y) {
        b.x = Math.ceil((a.x + a.width + gap) / gap) * gap;
        changed.set(b.id, { x: b.x, y: b.y });
        queue.push(b.id);
      }
    }
  }
  return changed;
}

export function groupedSourceId(sourceId, groups) {
  return groups.find(group => group.memberIds.includes(sourceId))?.id ?? sourceId;
}

export async function persistReflow(positions, previous, write, reconcile = () => previous) {
  const writes = await Promise.allSettled(Object.entries(positions).map(([id, position]) => write(id, position)));
  if (writes.every(result => result.status === 'fulfilled')) return { ok: true, rollbackFailed: false };
  const rollback = await Promise.allSettled(Object.entries(reconcile()).map(([id, position]) => write(id, position)));
  return { ok: false, rollbackFailed: rollback.some(result => result.status === 'rejected') };
}

// Writes for one widget are ordered; obsolete queued positions are skipped.
export function createPositionWriter(write, currentPosition) {
  const tails = new Map();
  return (id, position) => {
    const previous = tails.get(id) ?? Promise.resolve();
    const task = previous.catch(() => {}).then(async () => {
      const current = currentPosition(id);
      if (!current || current.x !== position.x || current.y !== position.y) return;
      await write(id, position);
    });
    tails.set(id, task);
    void task.finally(() => { if (tails.get(id) === task) tails.delete(id); }).catch(() => {});
    return task;
  };
}
