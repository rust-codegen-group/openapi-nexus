import assert from 'node:assert/strict';
import test from 'node:test';
import { Escaped, MixedScalars, Score } from '../generated/enum-constants/dist/index.mjs';

test('enum keys and values survive quoting, escaping and prototype-sensitive names', () => {
  const keys = ["O'Reilly", 'part\\number', 'line\nbreak', '__proto__', 'class', '50%L'];
  assert.deepEqual(Escaped, Object.fromEntries(keys.map((key) => [key, key])));
  assert.equal(Object.getPrototypeOf(Escaped), Object.prototype);
  assert.equal(Object.hasOwn(Escaped, '__proto__'), true);
});

test('mixed enum values keep their scalar types even when keys stringify equally', () => {
  assert.deepEqual(MixedScalars, {
    false: false,
    true: true,
    null: null,
    '-4': -4,
    '-0.25': -0.25,
    '1': '1',
    '1_2': 1,
  });
  assert.equal(Score['1.0'], 1);
});
