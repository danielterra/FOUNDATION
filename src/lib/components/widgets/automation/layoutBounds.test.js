import { test } from 'node:test';
import assert from 'node:assert/strict';
import { flowContentBounds, screenRectToFlow } from './layout.js';

test('flow bounds include nodes, back edges and labels outside node extents', () => {
 const bounds = flowContentBounds([{position:{x:40,y:40},data:{nodeType:'automation_CodeTask'}}], [{x:-100,y:-90,width:900,height:240}], 64);
 assert.deepEqual(bounds, {x:164,y:154,width:1028,height:600});
});


test('long transformed label expands flow bounds even when nodes and paths fit', () => {
 const label = screenRectToFlow({left: 850, top: 200, width: 600, height: 40}, {left: 100, top: 100}, 0.5, 0.5, {x: 40, y: 20});
 assert.deepEqual(label, {x:1460,y:180,width:1200,height:80});
 const bounds = flowContentBounds([{position:{x:40,y:40},data:{nodeType:'automation_CodeTask'}}], [label]);
 assert.ok(bounds.width >= 2724);
});
