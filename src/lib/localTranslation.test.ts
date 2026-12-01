import assert from 'node:assert/strict';
import { localTargetCode, localTranslationQualityForPair, localTranslationSources, localTranslationTargets } from './localTranslation.ts';

assert.equal(localTargetCode(' English '), 'en');
assert.equal(localTargetCode('简体中文'), 'zh');
assert.equal(localTargetCode('繁体中文'), 'zh');
assert.equal(localTargetCode('en'), 'en');
assert.equal(localTargetCode('粵語'), 'yue');
assert.equal(localTargetCode('Cantonese'), 'yue');
assert.equal(localTargetCode('unsupported'), '');
assert.deepEqual(localTranslationSources([]), []);
assert.deepEqual(localTranslationSources([
  { source: 'zh' },
  { source: 'en' },
  { source: 'ja' },
  { source: 'zh' },
]), ['zh', 'en', 'ja']);
assert.deepEqual(localTranslationTargets(['English']), ['English', 'zh', 'yue']);
assert.deepEqual(localTranslationTargets(['繁体中文', 'English']), ['繁体中文', 'English', 'yue']);

assert.deepEqual(localTranslationTargets(['English', '日本語']), ['English', 'zh', 'yue']);
assert.equal(localTranslationQualityForPair('yue', 'English'), 'enhanced');
assert.equal(localTranslationQualityForPair('en', '粵語'), 'enhanced');
assert.equal(localTranslationQualityForPair('zh', 'English'), 'standard');
