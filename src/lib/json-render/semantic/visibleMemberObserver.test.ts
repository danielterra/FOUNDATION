import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createJiti } from 'jiti';
const { createVisibleMemberObserver } = await createJiti(import.meta.url).import('./visibleMemberObserver.ts') as typeof import('./visibleMemberObserver');

class FakeObserver {
  static current: FakeObserver;
  private callback: IntersectionObserverCallback;
  nodes = new Set<Element>();
  disconnected = false;
  constructor(callback: IntersectionObserverCallback) { this.callback = callback; FakeObserver.current = this; }
  observe(node: Element) { this.nodes.add(node); }
  unobserve(node: Element) { this.nodes.delete(node); }
  disconnect() { this.disconnected = true; this.nodes.clear(); }
  emit(node: Element, visible: boolean) { this.callback([{ target: node, isIntersecting: visible } as IntersectionObserverEntry], this as unknown as IntersectionObserver); }
}
const node = () => ({ closest: () => null }) as unknown as HTMLElement;

test('só mantém autores visíveis e libera cada referência na desmontagem', () => {
  const retained: string[] = [], released: string[] = [];
  const observer = createVisibleMemberObserver(iri => { retained.push(iri); return () => released.push(iri); }, FakeObserver as unknown as typeof IntersectionObserver);
  const one = node(), two = node();
  const first = observer.observe(one, { iri: 'pessoa', groupIri: 'grupo' });
  const second = observer.observe(two, { iri: 'pessoa', groupIri: 'grupo' });
  assert.deepEqual(retained, []);
  FakeObserver.current.emit(one, true); FakeObserver.current.emit(two, true);
  assert.deepEqual(retained, ['pessoa', 'pessoa']);
  FakeObserver.current.emit(one, false); assert.deepEqual(released, ['pessoa']);
  first.destroy(); second.destroy(); observer.destroy();
  assert.deepEqual(released, ['pessoa', 'pessoa']); assert.equal(FakeObserver.current.disconnected, true);
});

test('trocar autor ou grupo libera vínculo e mantém apenas o atual', () => {
  const retained: string[] = [], released: string[] = [];
  const observer = createVisibleMemberObserver(iri => { retained.push(iri); return () => released.push(iri); }, FakeObserver as unknown as typeof IntersectionObserver);
  const row = node(), binding = observer.observe(row, { iri: 'a', groupIri: 'grupo-a' });
  FakeObserver.current.emit(row, true); binding.update({ iri: 'b', groupIri: 'grupo-b' });
  assert.deepEqual(retained, ['a', 'b']); assert.deepEqual(released, ['a']);
  binding.update({ iri: 'b', groupIri: '' }); assert.deepEqual(released, ['a', 'b']);
  observer.destroy(); binding.destroy(); assert.deepEqual(released, ['a', 'b']);
});

test('sem IntersectionObserver mantém fallback e não consulta autores', () => {
  let calls = 0;
  const observer = createVisibleMemberObserver(() => { calls++; return () => {}; }, undefined);
  const binding = observer.observe(node(), { iri: 'a', groupIri: 'grupo' });
  binding.destroy(); observer.destroy(); assert.equal(calls, 0);
});
