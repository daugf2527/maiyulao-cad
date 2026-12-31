#!/usr/bin/env node
// 用 picomatch 2.3.x（dorny/paths-filter@v4 所捆绑的版本）重算判定表：
//   node gen_picomatch_oracle.js <picomatch 目录> <oracle.json>
// 只改写每条用例的 negated/source/matches，模式与路径语料保持不变。
'use strict';
const fs = require('fs');
const [dir, file] = process.argv.slice(2);
const pm = require(dir);
const version = require(`${dir}/package.json`).version;
if (!version.startsWith('2.3.')) throw new Error(`picomatch 2.3.x required, got ${version}`);
const oracle = JSON.parse(fs.readFileSync(file, 'utf8'));
const toHex = bits => {
  let out = '';
  for (let i = 0; i < bits.length; i += 4) out += parseInt(bits.slice(i, i + 4).padEnd(4, '0'), 2).toString(16);
  return out;
};
oracle.picomatch = version;
oracle.cases = oracle.cases.map(({ pattern }) => {
  const m = pm(pattern, { dot: true }, true);
  return {
    pattern,
    negated: Boolean(m.state.negated),
    source: pm.makeRe(pattern, { dot: true }).source,
    matches: toHex(oracle.paths.map(p => (m(p) ? '1' : '0')).join('')),
  };
});
fs.writeFileSync(file, JSON.stringify(oracle, null, 1) + '\n');
