// node --experimental-strip-types scripts/check-scan-feedback.mjs
// Physical cards can't be presented to Maestro. Check the failure modes of the pure scanner logic:
// flipped corner identities, a collapsed quad, missed cent boundaries, disabled alerts,
// crossed prices, legacy settings, interrupted writes and losing cards in a long session.
import assert from 'node:assert/strict';
import { alignCorners, alertTier, alertPrices, parsePrices } from '../src/scan/feedback.ts';
import { decodeTray, appendRecord } from '../src/scan/tray-storage.ts';

const a = [70,190,320,190,320,540,70,540];
for (const shift of [0,2,4,6]) {
  const rotated = [...a.slice(shift), ...a.slice(0,shift)];
  assert.deepEqual(alignCorners(a, rotated), a);
}
assert.equal(alignCorners(a, Array(8).fill(100)), null);
assert.equal(alignCorners(a, [NaN,...a.slice(1)]), null);
assert.deepEqual(alignCorners(a, a.map(x => x + 2)), a.map(x => x + 2));
const limits = [500,5000,10000];
for (const [p,t] of [[null,0],[4.99,0],[5,1],[49.99,1],[50,2],[99.99,2],[100,3],[175,3]]) {
  assert.equal(alertTier(p,limits), t);
  assert.equal(alertTier(p,null), 0);
}
assert.deepEqual(parsePrices(['5','50','100']), limits);
assert.deepEqual(parsePrices(['2,50','3.01','11']), [250,301,1100]);
for (const bad of [['5','5','100'],['5','51','50'],['0','5','15'],['2','3.123','4'],['','2','3']]) {
  assert.equal(parsePrices(bad),null);
}
assert.deepEqual(alertPrices(undefined,5),limits);
assert.deepEqual(alertPrices(undefined,50),[5000,10000,15000]);
assert.deepEqual(alertPrices(undefined,null),limits);
const first = { key:'1', printing:{name:'A\nB'}, copies:2 };
const snapshot = JSON.stringify([first]);
assert.deepEqual(decodeTray(snapshot),[first]);
let file = snapshot;
for (let n=2;n<=1000;n++) file+=appendRecord({...first,key:String(n)});
const saved=decodeTray(file);
assert.equal(saved.length,1000);
assert.equal(saved[999].key,'1000');
assert.deepEqual(decodeTray(file+'\n{"key":'),saved);
assert.throws(()=>decodeTray('['));
assert.throws(()=>decodeTray(snapshot+'\n{bad\n{}'));
console.log('Scanner checks passed, including 1,000 saved cards');
