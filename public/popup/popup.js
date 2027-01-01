//
//  popup.js
//  Hoshi Reader
//
//  Copyright © 2026 Manhhao.
//  Copyright © 2023-2025 Yomitan Authors.
//  Copyright © 2021-2022 Yomichan Authors.
//  SPDX-License-Identifier: GPL-3.0-or-later
//

const HOSHI_HTTP_SCHEME = /Windows|Android/.test(navigator.userAgent);
function hoshiSchemeUrl(scheme, path = '') {
    return HOSHI_HTTP_SCHEME ? `http://${scheme}.localhost/${path}` : `${scheme}://localhost/${path}`;
}

const KANJI_RANGE = '\u4E00-\u9FFF\u3400-\u4DBF\uF900-\uFAFF\u3005';
const KANJI_PATTERN = new RegExp(`[${KANJI_RANGE}]`);
const KANJI_SEGMENT_PATTERN = new RegExp(`[${KANJI_RANGE}]+|[^${KANJI_RANGE}]+`, 'g');
const KANA_PATTERN = /[\u3040-\u30FF\uFF66-\uFF9F]/;
const DEFAULT_HARMONIC_RANK = '9999999';
const SMALL_KANA_SET = new Set('ぁぃぅぇぉゃゅょゎァィゥェォャュョヮ');
const NUMERIC_TAG = /^\d+$/;
// this might not cover every tag
const POS_TAGS = new Set(['n', 'adj-i', 'adj-na', 'adj-no', 'v1', 'vk', 'vs', 'vs-i', 'vs-s', 'vz', 'vi', 'vt']);
let audioUrls = {};
let audioLists = {};
let lastSelection = '';
let currentDictionaryMedia = null;
let selectedDictionaries = {};
const headDictStyleNodes = new Map();
const headDictStyleRaw = new Map();

function escapeCssAttr(value) {
    return String(value).replace(/\\/g, '\\\\').replace(/"/g, '\\"');
}

function escapeHtmlAttr(value) {
    return String(value).replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}

function ensureHeadDictStyle(dictName, rawCss) {
    const css = rawCss ?? '';
    if (headDictStyleNodes.has(dictName) && headDictStyleRaw.get(dictName) === css) {
        return;
    }
    let styleEl = headDictStyleNodes.get(dictName);
    if (!styleEl || !styleEl.isConnected) {
        styleEl = document.createElement('style');
        styleEl.dataset.dictStyle = dictName;
        document.head.appendChild(styleEl);
        headDictStyleNodes.set(dictName, styleEl);
    }
    headDictStyleRaw.set(dictName, css);
    const escaped = escapeCssAttr(dictName);
    styleEl.textContent = `:where(div)[data-dictionary="${escaped}"] {\n@media (prefers-color-scheme: light) { color: #000; }\n@media (prefers-color-scheme: dark) { color: #fff; }\n${css}\n}`;
}

window.syncDictionaryStyles = function(styles) {
    if (!styles || typeof styles !== 'object') return;
    for (const [dictName, css] of Object.entries(styles)) {
        ensureHeadDictStyle(dictName, css);
    }
};

// The parent translates UI strings. Change labels in place to preserve selections and scroll.
let popupLabels = {};

function setPopupLocale(locale, labels) {
    if (popupLabels.back && document.documentElement.lang === locale) return;
    document.documentElement.lang = locale;
    popupLabels = labels;
    document.getElementById('nav-back').title = labels.back;
    document.getElementById('nav-forward').title = labels.forward;
    document.getElementById('popup-close').title = labels.close;
    document.querySelector('.overlay-close').title = labels.close;
    refreshPopupLabels();
}

function refreshPopupLabels() {
    document.querySelectorAll('.button-slot').forEach(updateSlotTitle);
    document.querySelectorAll('.bd-sense-pick').forEach(updateSenseTitle);
    document.querySelectorAll('.bd-sense-dir-btn').forEach(btn => btn.title = popupLabels.directory);
    document.querySelectorAll('[data-bd-label]').forEach(node => {
        node.textContent = popupLabels[node.dataset.bdLabel];
    });
    const input = document.querySelector('.bd-sense-dir-header input');
    if (input) {
        input.placeholder = directoryPlaceholder(input.dataset.dictionary, input.dataset.count);
        document.querySelector('.bd-sense-dir-close').title = popupLabels.close;
    }
}

function updateSlotTitle(slot) {
    const { kind, state, slotIndex } = slot.dataset;
    if (kind === 'audio') {
        slot.title = state === 'error' ? popupLabels.audioError : popupLabels.play;
        return;
    }
    if (kind === 'mine-edit') {
        slot.title = popupLabels.advancedMine || popupLabels.mine;
        return;
    }
    const label = kind === 'note' ? popupLabels.note
        : state === 'error' ? popupLabels.checkError
        : state === 'duplicate' ? popupLabels.duplicate : popupLabels.mine;
    slot.title = window.cardFormatCount > 1 ? `${label} · ${Number(slotIndex) + 1}` : label;
}

function updateSenseTitle(btn) {
    const selected = btn.parentElement.classList.contains('bd-sense-selected');
    btn.title = selected ? popupLabels.selected : popupLabels.select;
    btn.setAttribute('aria-pressed', String(selected));
}

function directoryPlaceholder(dictName, count) {
    return `${dictName} · ${popupLabels.filter} (${count})…`;
}

function el(tag, props = {}, children = []) {
    const element = document.createElement(tag);
    for (const [key, value] of Object.entries(props)) {
        if (key in element) {
            element[key] = value;
        } else {
            element.setAttribute(key, value);
        }
    }
    
    if (children.length) {
        element.append(...children);
    }
    
    return element;
}

function wrapKanji(text) {
    const nodes = [];
    for (const ch of text) {
        if (KANJI_PATTERN.test(ch)) {
            nodes.push(el('span', { className: 'kanji-char', textContent: ch }));
        } else {
            nodes.push(document.createTextNode(ch));
        }
    }
    return nodes;
}

function toHiragana(text) {
    return text.replace(/[\u30A1-\u30F6]/g, ch => String.fromCharCode(ch.charCodeAt(0) - 0x60));
}

function toKebabCase(str) {
    return str.replace(/([A-Z])/g, (_, c, i) => (i ? '-' : '') + c.toLowerCase());
}

// https://github.com/yomidevs/yomitan/blob/c0abb9e98a15aeb6b6f8f6e2d91fe5e54240b54a/ext/js/language/ja/japanese.js#L332
function isStringPartiallyJapanese(str) {
    if (str.length === 0) { return false; }
    for (const c of str) {
        if (window.hoshiSelection?.isCodePointJapanese(c.codePointAt(0))) {
            return true;
        }
    }
    return false;
}

// https://github.com/yomidevs/yomitan/blob/c0abb9e98a15aeb6b6f8f6e2d91fe5e54240b54a/ext/js/language/zh/chinese.js#L54
function isStringPartiallyChinese(text) {
    if (!text) {
        return false;
    }
    return KANJI_PATTERN.test(text) || /[\u3100-\u312F\u31A0-\u31BF]/.test(text);
}

// https://github.com/yomidevs/yomitan/blob/c0abb9e98a15aeb6b6f8f6e2d91fe5e54240b54a/ext/js/language/text-utilities.js#L28
function getLanguageFromText(text, language) {
    const partiallyJapanese = isStringPartiallyJapanese(text);
    const partiallyChinese = isStringPartiallyChinese(text);
    if (!['zh', 'yue'].includes(language ?? '')) {
        if (partiallyJapanese) {
            return 'ja';
        }
        if (partiallyChinese) {
            return 'zh';
        }
    }
    return language ?? null;
}

function openExternalLink(url) {
    webkit.messageHandlers.openLink.postMessage(url);
}

function showDescription(element) {
    const description = element.getAttribute('data-description');
    if (!description) {
        return;
    }
    const overlay = document.querySelector('.overlay');
    document.querySelector('.overlay-content').textContent = description;
    overlay.style.display = 'block';
}

function closeOverlay() {
    document.querySelector('.overlay').style.display = 'none';
}

// https://github.com/yomidevs/yomitan/blob/c24d4c9b39ceec1b5fd133df774c41972e9ebbdc/ext/js/language/ja/japanese.js#L171
function createFuriganaSegment(text, reading) {
    return {text, reading};
}

// https://github.com/yomidevs/yomitan/blob/c24d4c9b39ceec1b5fd133df774c41972e9ebbdc/ext/js/language/ja/japanese.js#L242
function getFuriganaKanaSegments(text, reading) {
    const textLength = text.length;
    const newSegments = [];
    let start = 0;
    let state = (reading[0] === text[0]);
    for (let i = 1; i < textLength; ++i) {
        const newState = (reading[i] === text[i]);
        if (state === newState) { continue; }
        newSegments.push(createFuriganaSegment(text.substring(start, i), state ? '' : reading.substring(start, i)));
        state = newState;
        start = i;
    }
    newSegments.push(createFuriganaSegment(text.substring(start, textLength), state ? '' : reading.substring(start, textLength)));
    return newSegments;
}

// https://github.com/yomidevs/yomitan/blob/c24d4c9b39ceec1b5fd133df774c41972e9ebbdc/ext/js/language/ja/japanese.js#L182
function segmentizeFurigana(reading, readingNormalized, groups, groupsStart) {
    const groupCount = groups.length - groupsStart;
    if (groupCount <= 0) {
        return reading.length === 0 ? [] : null;
    }
    
    const group = groups[groupsStart];
    const {isKana, text} = group;
    const textLength = text.length;
    if (isKana) {
        const {textNormalized} = group;
        if (textNormalized !== null && readingNormalized.startsWith(textNormalized)) {
            const segments = segmentizeFurigana(
                                                reading.substring(textLength),
                                                readingNormalized.substring(textLength),
                                                groups,
                                                groupsStart + 1,
                                                );
            if (segments !== null) {
                if (reading.startsWith(text)) {
                    segments.unshift(createFuriganaSegment(text, ''));
                } else {
                    segments.unshift(...getFuriganaKanaSegments(text, reading));
                }
                return segments;
            }
        }
        return null;
    } else {
        let result = null;
        for (let i = reading.length; i >= textLength; --i) {
            const segments = segmentizeFurigana(
                                                reading.substring(i),
                                                readingNormalized.substring(i),
                                                groups,
                                                groupsStart + 1,
                                                );
            if (segments !== null) {
                if (result !== null) {
                    // More than one way to segmentize the tail; mark as ambiguous
                    return null;
                }
                const segmentReading = reading.substring(0, i);
                segments.unshift(createFuriganaSegment(text, segmentReading));
                result = segments;
            }
            // There is only one way to segmentize the last non-kana group
            if (groupCount === 1) {
                break;
            }
        }
        return result;
    }
}

function segmentFurigana(expression, reading) {
    if (!reading || reading === expression) {
        return [[expression, '']];
    }
    
    const groups = [];
    const segmentMatches = expression.match(KANJI_SEGMENT_PATTERN) || [];
    for (const text of segmentMatches) {
        const isKana = !KANJI_PATTERN.test(text[0]);
        const textNormalized = isKana ? toHiragana(text) : null;
        groups.push({isKana, text, textNormalized});
    }
    
    const readingNormalized = toHiragana(reading);
    const segments = segmentizeFurigana(reading, readingNormalized, groups, 0);
    
    if (segments !== null) {
        return segments.map(seg => [seg.text, seg.reading]);
    }
    
    return [[expression, reading]];
}

function buildFuriganaEl(parent, expression, reading) {
    const segments = segmentFurigana(expression, reading);
    for (const [text, furigana] of segments) {
        if (furigana) {
            const ruby = el('ruby', {}, wrapKanji(text));
            ruby.appendChild(el('rt', { textContent: furigana }));
            parent.appendChild(ruby);
        } else {
            parent.append(...wrapKanji(text));
        }
    }
    return segments.length === 1 && segments[0][1];
}

function constructFurigana(expression, reading) {
    let result = '';
    for (const [text, furigana] of segmentFurigana(expression, reading)) {
        result += furigana ? `<ruby>${text}<rt>${furigana}</rt></ruby>` : text;
    }
    return result;
}

function constructFuriganaPlain(expression, reading) {
    let result = '';
    for (const [text, furigana] of segmentFurigana(expression, reading)) {
        if (furigana) {
            result += `${text}[${furigana}]`;
        } else {
            // space to separate from next furigana segment, not sure if this is the correct solution
            result += `${text} `;
        }
    }
    return result;
}

// !AI SLOP! function to preprocess css
function constructDictCss(css, dictName) {
    if (!css) {
        return '';
    }
    const prefix = `.yomitan-glossary [data-dictionary="${escapeCssAttr(dictName)}"]`;
    const parts = [];
    let i = 0;
    while (i < css.length) {
        while (i < css.length && /\s/.test(css[i])) {
            parts.push(css[i++]);
        }
        if (css.slice(i, i + 2) === '/*') {
            const end = css.indexOf('*/', i + 2);
            if (end === -1) break;
            parts.push(css.slice(i, end + 2));
            i = end + 2;
            continue;
        }
        const bracePos = css.indexOf('{', i);
        if (bracePos === -1) break;
        const selectorPart = css.slice(i, bracePos);
        const selectors = selectorPart.split(',').map(s => {
            const trimmed = s.trim();
            if (!trimmed) return '';
            if (trimmed.startsWith('&')) {
                return s;
            }
            return `${prefix} ${trimmed}`;
        });
        parts.push(selectors.join(', '), ' {');
        i = bracePos + 1;
        let depth = 1;
        let blockStart = i;
        while (i < css.length && depth > 0) {
            if (css[i] === '{') depth++;
            else if (css[i] === '}') depth--;
            i++;
        }
        const blockContent = css.slice(blockStart, i - 1);
        if (blockContent.includes('{')) {
            let pos = 0;
            let properties = '';
            let nestedRules = '';
            while (pos < blockContent.length) {
                while (pos < blockContent.length && /\s/.test(blockContent[pos])) {
                    pos++;
                }
                if (pos >= blockContent.length) break;
                let nextSemi = blockContent.indexOf(';', pos);
                let nextBrace = blockContent.indexOf('{', pos);
                if (nextBrace !== -1 && (nextSemi === -1 || nextBrace < nextSemi)) {
                    let nestedDepth = 1;
                    let nestedEnd = nextBrace + 1;
                    while (nestedEnd < blockContent.length && nestedDepth > 0) {
                        if (blockContent[nestedEnd] === '{') nestedDepth++;
                        else if (blockContent[nestedEnd] === '}') nestedDepth--;
                        nestedEnd++;
                    }
                    nestedRules += blockContent.slice(pos, nestedEnd);
                    pos = nestedEnd;
                } else if (nextSemi !== -1) {
                    properties += blockContent.slice(pos, nextSemi + 1);
                    pos = nextSemi + 1;
                } else {
                    properties += blockContent.slice(pos);
                    break;
                }
            }
            parts.push(properties);
            if (nestedRules) {
                parts.push(constructDictCss(nestedRules, dictName));
            }
        } else {
            parts.push(blockContent);
        }
        parts.push('}');
    }
    return parts.join('');
}

function applyTableStyles(html) {
    const tableStyle = 'table-layout:auto;border-collapse:collapse;';
    const cellStyle = 'border-style:solid;padding:0.25em;vertical-align:top;border-width:1px;border-color:currentColor;';
    const thStyle = 'font-weight:bold;' + cellStyle;
    
    return html
    .replace(/<table(?=[>\s])/g, `<table style="${tableStyle}"`)
    .replace(/<th(?=[>\s])/g, `<th style="${thStyle}"`)
    .replace(/<td(?=[>\s])/g, `<td style="${cellStyle}"`);
}

function applyImageStyles(node, imageContainer, aspectRatioSizer, imageBackground, image, filename, appearance, useEmUnits) {
    // .gloss-image-link
    node.style.cssText += 'display:inline-block;position:relative;line-height:1;max-width:100%;';
    // .gloss-image-container
    imageContainer.style.cssText += `display:inline-block;white-space:nowrap;max-width:100%;max-height:100vh;position:relative;vertical-align:top;line-height:0;overflow:hidden;font-size:${useEmUnits ? '1em' : '1px'};`;
    // .gloss-image-link[data-has-aspect-ratio=true] .gloss-image-sizer
    aspectRatioSizer.style.cssText += 'display:inline-block;width:0;vertical-align:top;font-size:0;';
    // .gloss-image-link[data-has-aspect-ratio=true] .gloss-image
    image.style.cssText += 'display:inline-block;vertical-align:top;object-fit:contain;border:none;outline:none;position:absolute;left:0;top:0;width:100%;height:100%;';
    // .gloss-image-background, set image url directly
    if (appearance === 'monochrome') {
        imageBackground.style.cssText += `--image:url("${filename}");position:absolute;left:0;top:0;width:100%;height:100%;-webkit-mask-repeat:no-repeat;-webkit-mask-position:center center;-webkit-mask-mode:alpha;-webkit-mask-size:contain;-webkit-mask-image:var(--image);mask-repeat:no-repeat;mask-position:center center;mask-mode:alpha;mask-size:contain;mask-image:var(--image);background-color:currentColor;`;
        image.style.opacity = '0';
    }
}

function getMediaFilename(dictionary, path) {
    const key = `${dictionary}\n${path}`;
    if (!currentDictionaryMedia.has(key)) {
        const extension = path.split('.').pop();
        currentDictionaryMedia.set(key, {
            dictionary,
            path,
            filename: `hoshi_dict_${currentDictionaryMedia.size}.${extension}`,
        });
    }
    return currentDictionaryMedia.get(key).filename;
}

function setStructuredContentElementStyle(element, style) {
    for (const [property, value] of Object.entries(style)) {
        if ((property === 'marginTop' || property === 'marginLeft' || property === 'marginRight' || property === 'marginBottom') && typeof value === 'number') {
            element.style[property] = `${value}em`;
        } else {
            element.style[property] = value;
        }
    }
}

const COMPACT_GLOSSARIES_ANKI = `.yomitan-glossary ul[data-sc-content="glossary"] > li:not(:first-child)::before, .yomitan-glossary .glossary-list > li:not(:first-child)::before { white-space: pre-wrap; content: " | "; display: inline; color: rgb(119, 119, 119); }
.yomitan-glossary ul[data-sc-content="glossary"] > li, .yomitan-glossary .glossary-list > li { display: inline; }
.yomitan-glossary ul[data-sc-content="glossary"], .yomitan-glossary .glossary-list { display: inline; list-style: none; padding-left: 0px; }`;

// the following two should roughly match the glossary format of yomitan and keep compatibility with notetypes like lapis
// 23.01.2026: this still has some differences
// 24.01.2026: should be a bit closer now
// 25.01.2026: fixed jmdict
// 19.02.2026: fixed jmdict legacy
// 24.03.2026: fixed compact glossaries for jmdict legacy
function constructGlossariesForMining(entryIndex) {
    if (!window.lookupEntries || entryIndex >= window.lookupEntries.length) {
        return { glossary: null, singleGlossaries: {} };
    }

    const entry = window.lookupEntries[entryIndex];
    const singleGlossaries = Object.create(null);
    const formattedStyles = new Map();
    const getFormattedStyle = (dictName) => {
        if (formattedStyles.has(dictName)) return formattedStyles.get(dictName);
        const css = window.dictionaryStyles?.[dictName] ?? '';
        const formatted = css
            ? constructDictCss(css, dictName)
                .replace(/\s+/g, ' ')
                .replace(/\s*\{\s*/g, ' { ')
                .replace(/\s*\}\s*/g, ' }\n')
                .replace(/;\s*/g, '; ')
                .trim()
            : '';
        formattedStyles.set(dictName, formatted);
        return formatted;
    };

    let singleLastDict = null;
    let singleCurrent = '';
    let singlePrevTags = null;
    const flushSingle = () => {
        if (!singleLastDict) return;
        let html = `<div style="text-align: left;" class="yomitan-glossary"><ol>${singleCurrent}</ol>`;
        const formatted = getFormattedStyle(singleLastDict);
        if (formatted) html += `<style>${formatted}</style>`;
        if (window.compactGlossariesAnki) html += `<style>${COMPACT_GLOSSARIES_ANKI}</style>`;
        html += `</div>`;
        singleGlossaries[singleLastDict] = html;
        singleCurrent = '';
    };

    let glossaryItems = '';
    const usedStyles = new Map();
    let allLastDict = '';
    let allPrevTags = null;
    let allIndex = 0;

    entry.glossaries.forEach(g => {
        const dictName = g.dictionary;
        const escapedAttr = escapeHtmlAttr(dictName);
        const tempDiv = document.createElement('div');
        try {
            renderStructuredContent(tempDiv, JSON.parse(g.content), null, dictName, true);
        } catch {
            renderStructuredContent(tempDiv, g.content, null, dictName, true);
        }
        const content = applyTableStyles(tempDiv.innerHTML);
        const parsedTags = parseTags(g.definitionTags).filter(tag => !NUMERIC_TAG.test(tag));
        const posTags = [...new Set(parsedTags.filter(isPartOfSpeech))].sort();
        const currentTags = JSON.stringify(posTags);

        const singleDictChanged = singleLastDict !== dictName;
        if (singleDictChanged) {
            flushSingle();
            singleLastDict = dictName;
            singlePrevTags = null;
        }
        const singleFiltered = parsedTags.filter(tag => !isPartOfSpeech(tag) || !(singlePrevTags !== null && singlePrevTags === currentTags));
        const singleTags = singleFiltered.length > 0 ? singleFiltered.join(', ') : '';
        const singleLabel = singleDictChanged
            ? (singleTags ? `(${singleTags}, ${dictName})` : `(${dictName})`)
            : (singleTags ? `(${singleTags})` : '');
        singleCurrent += `<li data-dictionary="${escapedAttr}"><i>${escapeHtmlAttr(singleLabel)}</i> <span>${content}</span></li>`;
        singlePrevTags = currentTags;

        if (!window.excludedDictionaries.includes(dictName)) {
            const newDict = dictName !== allLastDict;
            if (newDict) {
                allIndex = 1;
                allLastDict = dictName;
                allPrevTags = null;
            } else {
                allIndex++;
            }
            const allFiltered = parsedTags.filter(tag => !isPartOfSpeech(tag) || !(allPrevTags !== null && allPrevTags === currentTags));
            const allTags = allFiltered.length > 0 ? allFiltered.join(', ') : '';
            const allLabel = newDict
                ? (allTags ? `(${allIndex}, ${allTags}, ${dictName})` : `(${allIndex}, ${dictName})`)
                : (allTags ? `(${allIndex}, ${allTags})` : `(${allIndex})`);
            glossaryItems += `<li data-dictionary="${escapedAttr}"><i>${escapeHtmlAttr(allLabel)}</i> <span>${content}</span></li>`;
            allPrevTags = currentTags;
            if (!usedStyles.has(dictName)) {
                const formatted = getFormattedStyle(dictName);
                if (formatted) usedStyles.set(dictName, formatted);
            }
        }
    });

    flushSingle();

    let stylesHtml = '';
    for (const formatted of usedStyles.values()) {
        stylesHtml += `<style>${formatted}</style>`;
    }
    if (window.compactGlossariesAnki) {
        stylesHtml += `<style>${COMPACT_GLOSSARIES_ANKI}</style>`;
    }

    return {
        glossary: `<div style="text-align: left;" class="yomitan-glossary"><ol>${glossaryItems}</ol>${stylesHtml}</div>`,
        singleGlossaries,
    };
}

function constructSingleGlossaryHtml(entryIndex) {
    return constructGlossariesForMining(entryIndex).singleGlossaries;
}

function constructGlossaryHtml(entryIndex) {
    return constructGlossariesForMining(entryIndex).glossary;
}

function constructFrequencyHtml(frequencies) {
    if (!frequencies || frequencies.length === 0) {
        return '';
    }
    
    let result = '<ul style="text-align: left;">';
    frequencies.forEach(freqGroup => {
        if (!freqGroup?.frequencies?.length) {
            return;
        }
        const dictName = freqGroup.dictionary || '';
        freqGroup.frequencies.forEach(freq => {
            result += `<li>${dictName}: ${freq.displayValue || freq.value}</li>`;
        });
    });
    result += '</ul>';
    return result;
}

function constructPitchPositionHtml(pitches) {
    if (!pitches?.length) {
        return '';
    }
    
    let result = '<ol>';
    pitches.forEach(pitchGroup => {
        pitchGroup.pitches.forEach(accent => {
            const downsteps = typeof accent.position === 'string' ? getDownstepPositions(accent.position) : accent.position;
            result += `<li><span style="display:inline;"><span>[</span><span>${downsteps}</span><span>]</span></span></li>`;
        });
    });
    result += '</ol>';
    return result;
}

function constructPitchCategories(pitches, reading, rules) {
    if (!pitches?.length) {
        return '';
    }
    
    const verbOrAdj = isVerbOrAdjective(rules);
    const categories = [];
    pitches.forEach(pitchGroup => {
        pitchGroup.pitches.forEach(accent => {
            const category = getPitchCategory(reading, accent.position, verbOrAdj);
            if (category && !categories.includes(category)) {
                categories.push(category);
            }
        });
    });
    return categories.join(',');
}

function constructPitchAccentGraphsHtml(pitches, reading) {
    if (!pitches?.length) {
        return '';
    }
    
    const morae = getKanaMorae(reading);
    const seen = new Set();
    const graphs = [];
    pitches.forEach(pitchGroup => {
        pitchGroup.pitches.forEach(accent => {
            if (window.deduplicatePitchAccents) {
                const pattern = pitchPattern(accent.position, morae.length);
                if (seen.has(pattern)) {
                    return;
                }
                seen.add(pattern);
            }
            graphs.push(createPronunciationGraph(morae, accent.position).outerHTML);
        });
    });
    
    if (graphs.length === 0) {
        return '';
    }
    if (graphs.length === 1) {
        return graphs[0];
    }
    return `<ol>${graphs.map(g => `<li>${g}</li>`).join('')}</ol>`;
}

// https://github.com/yomidevs/yomitan/blob/d810b2f0842536d24ab82b6cd75d00841710e57b/ext/js/display/structured-content-generator.js#L64
function createDefinitionImage(data, dictionary, exporting = false) {
    const {
        path,
        width = 100,
        height = 100,
        preferredWidth,
        preferredHeight,
        title,
        pixelated,
        imageRendering,
        appearance,
        background,
        collapsed,
        collapsible,
        verticalAlign,
        border,
        borderRadius,
        sizeUnits,
        data: nodeData,
    } = data;
    
    const hasPreferredWidth = (typeof preferredWidth === 'number');
    const hasPreferredHeight = (typeof preferredHeight === 'number');
    const hasDimensions = (hasPreferredWidth || hasPreferredHeight || typeof data.width === 'number' || typeof data.height === 'number');
    const invAspectRatio = (
                            hasPreferredWidth && hasPreferredHeight ?
                            preferredHeight / preferredWidth :
                            height / width
                            );
    const usedWidth = (
                       hasPreferredWidth ?
                       preferredWidth :
                       (hasPreferredHeight ? preferredHeight / invAspectRatio : width)
                       );
    
    const node = document.createElement(exporting ? 'span' : 'a');
    node.classList.add('gloss-image-link');
    if (!exporting) {
        node.target = '_blank';
        node.rel = 'noreferrer noopener';
    }
    
    const imageContainer = document.createElement('span');
    imageContainer.classList.add('gloss-image-container');
    node.appendChild(imageContainer);
    
    const aspectRatioSizer = document.createElement('span');
    aspectRatioSizer.classList.add('gloss-image-sizer');
    imageContainer.appendChild(aspectRatioSizer);
    
    const imageBackground = document.createElement('span');
    imageBackground.classList.add('gloss-image-background');
    imageContainer.appendChild(imageBackground);
    
    const overlay = document.createElement('span');
    overlay.classList.add('gloss-image-container-overlay');
    imageContainer.appendChild(overlay);
    
    node.dataset.path = path;
    node.dataset.dictionary = dictionary;
    node.dataset.hasAspectRatio = 'true';
    node.dataset.imageRendering = typeof imageRendering === 'string' ? imageRendering : (pixelated ? 'pixelated' : 'auto');
    node.dataset.appearance = typeof appearance === 'string' ? appearance : 'auto';
    node.dataset.background = typeof background === 'boolean' ? `${background}` : 'true';
    node.dataset.collapsed = typeof collapsed === 'boolean' ? `${collapsed}` : 'false';
    node.dataset.collapsible = typeof collapsible === 'boolean' ? `${collapsible}` : 'true';
    if (typeof verticalAlign === 'string') {
        node.dataset.verticalAlign = verticalAlign;
    }
    if (typeof sizeUnits === 'string') {
        node.dataset.sizeUnits = sizeUnits;
    }
    
    aspectRatioSizer.style.paddingTop = `${invAspectRatio * 100}%`;
    
    if (typeof border === 'string') { imageContainer.style.border = border; }
    if (typeof borderRadius === 'string') { imageContainer.style.borderRadius = borderRadius; }
    imageContainer.style.width = `${usedWidth}em`;
    if (typeof title === 'string') {
        imageContainer.title = title;
    }
    
    if (!exporting) {
        const imageUrl = hoshiSchemeUrl('image', `?dictionary=${encodeURIComponent(dictionary)}&path=${encodeURIComponent(path)}`);
        if (shouldRenderDefinitionImageToCanvas(path, appearance, usedWidth, invAspectRatio)) {
            imageContainer.appendChild(createDefinitionImageCanvas(imageUrl, (canvas, sourceImage) => {
                renderDefinitionImageToCanvas(canvas, sourceImage, usedWidth, invAspectRatio, appearance);
            }));
        } else {
            const img = document.createElement('img');
            img.classList.add('gloss-image');
            img.alt = nodeData?.alt || title || '';
            if (!hasDimensions) {
                img.addEventListener('load', () => {
                    imageContainer.style.width = `${Math.min(img.naturalWidth, window.innerWidth - 20)}px`;
                    aspectRatioSizer.style.paddingTop = `${(img.naturalHeight / img.naturalWidth) * 100}%`;
                }, {once: true});
            } else if (!hasPreferredWidth && !hasPreferredHeight && sizeUnits === 'em') {
                img.addEventListener('load', () => {
                    const aspectRatio = img.naturalHeight / img.naturalWidth;
                    const widthEm = typeof data.width === 'number' ? data.width : data.height / aspectRatio;
                    imageContainer.style.width = `${widthEm}em`;
                    aspectRatioSizer.style.paddingTop = `${aspectRatio * 100}%`;
                }, {once: true});
            }
            img.src = imageUrl;
            imageContainer.appendChild(img);
        }
    } else {
        const alt = nodeData?.alt || title || '';
        const filename = (window.useAnkiConnect || window.embedMedia) ? getMediaFilename(dictionary, path) : null;
        const image = document.createElement(filename ? 'img' : 'span');
        image.classList.add('gloss-image');
        if (filename) {
            image.alt = alt;
            image.src = filename;
            if (sizeUnits === 'em') {
                const emSize = 14;
                const scaleFactor = 2 * window.devicePixelRatio;
                image.width = usedWidth * emSize * scaleFactor;
            } else {
                image.width = usedWidth;
            }
            image.height = image.width * invAspectRatio;
            applyImageStyles(node, imageContainer, aspectRatioSizer, imageBackground, image, filename, appearance, sizeUnits === 'em');
        } else {
            image.textContent = alt;
        }
        imageContainer.appendChild(image);
    }
    return node;
}

// ai slop
function shouldRenderDefinitionImageToCanvas(path, appearance, usedWidth, invAspectRatio) {
    return /\.svg$/i.test(path) && appearance === 'monochrome' && usedWidth <= 4 && (usedWidth * invAspectRatio) <= 4;
}

function createDefinitionImageCanvas(imageUrl, onLoad) {
    const canvas = document.createElement('canvas');
    canvas.classList.add('gloss-image');
    
    const sourceImage = new Image();
    sourceImage.addEventListener('load', () => {
        onLoad(canvas, sourceImage);
    }, {once: true});
    sourceImage.src = imageUrl;
    
    return canvas;
}

function renderDefinitionImageToCanvas(canvas, image, usedWidth, invAspectRatio, appearance) {
    const emSize = Number.parseFloat(getComputedStyle(document.documentElement).fontSize);
    const scaleFactor = Math.ceil(window.devicePixelRatio * 2);
    const pixelWidth = Math.round(usedWidth * emSize * scaleFactor);
    const pixelHeight = Math.round(usedWidth * emSize * invAspectRatio * scaleFactor);
    const maxCanvasSize = 256;
    const scale = Math.min(
                           1,
                           maxCanvasSize / Math.max(pixelWidth, pixelHeight),
                           Math.sqrt((maxCanvasSize * maxCanvasSize) / (pixelWidth * pixelHeight))
                           );
    
    canvas.style.width = '100%';
    canvas.style.height = '100%';
    canvas.width = Math.round(pixelWidth * scale);
    canvas.height = Math.round(pixelHeight * scale);
    
    const context = canvas.getContext('2d');
    if (!context) {
        return;
    }
    
    context.clearRect(0, 0, canvas.width, canvas.height);
    context.drawImage(image, 0, 0, canvas.width, canvas.height);
    
    if (appearance === 'monochrome') {
        context.globalCompositeOperation = 'source-in';
        context.fillStyle = window.matchMedia?.('(prefers-color-scheme: dark)')?.matches ? '#ffffff' : '#000000';
        context.fillRect(0, 0, canvas.width, canvas.height);
        context.globalCompositeOperation = 'source-over';
    }
}

// https://github.com/yomidevs/yomitan/blob/c0abb9e98a15aeb6b6f8f6e2d91fe5e54240b54a/ext/js/data/anki-note-data-creator.js#L177-L221
function getFrequencyHarmonicRank(frequencies) {
    if (!frequencies || frequencies.length === 0) {
        return DEFAULT_HARMONIC_RANK;
    }
    
    const values = [];
    const seenDictionaries = new Set();
    frequencies.forEach(freqGroup => {
        const dictionary = freqGroup?.dictionary;
        if (dictionary && seenDictionaries.has(dictionary)) {
            return;
        }
        if (dictionary) {
            seenDictionaries.add(dictionary);
        }
        
        const firstFreq = freqGroup?.frequencies?.[0];
        if (!firstFreq) {
            return;
        }
        
        const displayValue = firstFreq.displayValue;
        if (displayValue != null) {
            const match = String(displayValue).match(/^\d+/);
            if (match) {
                const parsed = Number.parseInt(match[0], 10);
                if (parsed > 0) {
                    values.push(parsed);
                    return;
                }
            }
        }
        
        const val = firstFreq.value;
        if (val && val > 0) {
            values.push(val);
        }
    });
    
    if (values.length === 0) {
        return DEFAULT_HARMONIC_RANK;
    }
    
    const sumOfReciprocals = values.reduce((sum, val) => sum + (1 / val), 0);
    return String(Math.floor(values.length / sumOfReciprocals));
}

async function buildMinePayload(expression, reading, frequencies, pitches, rules, matched, entryIndex, popupSelectionText, slotIndex, skipAudio = false) {
    const idx = entryIndex || 0;
    const generation = renderGeneration;
    const profile = window.hoshiContentLanguage || 'ja';
    const cache = audioUrls;
    const furigana = constructFurigana(expression, reading);
    const furiganaPlain = constructFuriganaPlain(expression, reading);
    currentDictionaryMedia = new Map();
    const { glossary, singleGlossaries } = constructGlossariesForMining(idx);
    const freqHarmonicRank = getFrequencyHarmonicRank(frequencies);
    const frequenciesHtml = constructFrequencyHtml(frequencies);
    const dictionaryMedia = currentDictionaryMedia;
    currentDictionaryMedia = null;
    const pitchPositions = constructPitchPositionHtml(pitches);
    const pitchCategories = constructPitchCategories(pitches, reading, rules);
    const pitchAccentGraphs = constructPitchAccentGraphsHtml(pitches, reading);
    
    const selectedDictionary = selectedDictionaries[idx]?.name || '';
    const selectedSense = window.belldandySelectedSenses?.[idx] || '';
    const effectiveSelectionText = (popupSelectionText && popupSelectionText.trim())
        ? popupSelectionText
        : selectedSense;
    
    if (!skipAudio && !cache[idx] && window.audioSources?.length && window.needsAudio) {
        cache[idx] = await fetchAudioUrl(expression, reading || expression, profile);
    }
    if (generation !== renderGeneration) {
        return null;
    }
    const audio = cache[idx] || '';
    return {
        profile,
        expression,
        reading,
        matched,
        furigana,
        furiganaPlain,
        frequenciesHtml,
        freqHarmonicRank,
        glossary,
        singleGlossaries: JSON.stringify(singleGlossaries),
        pitchPositions,
        pitchCategories,
        pitchAccentGraphs,
        pitches: JSON.stringify(pitches || []),
        popupSelectionText: effectiveSelectionText,
        selectedSense,
        audio,
        slotIndex: String(slotIndex),
        selectedDictionary,
        dictionaryMedia: JSON.stringify([...dictionaryMedia.values()])
    };
}

async function mineEntry(expression, reading, frequencies, pitches, rules, matched, entryIndex, popupSelectionText, slotIndex) {
    const payload = await buildMinePayload(expression, reading, frequencies, pitches, rules, matched, entryIndex, popupSelectionText, slotIndex);
    if (!payload) return false;
    return await webkit.messageHandlers.mineEntry.postMessage(payload);
}

function renderStructuredContent(parent, node, language = null, dictName = null, exporting = false) {
    if (typeof node === 'string') {
        node.split(/\r?\n/).forEach((line, i) => {
            if (i > 0) {
                parent.appendChild(document.createElement('br'));
            }
            if (line) {
                if (!language && !parent.hasAttribute('lang')) {
                    const detected = getLanguageFromText(line, language);
                    if (detected) {
                        parent.setAttribute('lang', detected);
                    }
                }
                if (!exporting && parent.tagName === 'RUBY' && line.trim()) {
                    const span = document.createElement('span');
                    span.textContent = line;
                    parent.appendChild(span);
                } else {
                    parent.appendChild(document.createTextNode(line));
                }
            }
        });
        return;
    }
    
    if (Array.isArray(node)) {
        const isStringArray = node.every(item => typeof item === 'string');
        const insideSpan = parent.tagName === 'SPAN';
        if (isStringArray && node.length > 1 && !insideSpan) {
            const ul = document.createElement('ul');
            ul.classList.add('glossary-list');
            node.forEach(child => {
                const li = document.createElement('li');
                li.appendChild(document.createTextNode(child));
                ul.appendChild(li);
            });
            parent.appendChild(ul);
            return;
        }
        
        const items = node.map(item =>
                               item?.type === 'structured-content' ? item.content : item
                               );
        const isLinkArray = items.every(item => item?.tag === 'a');
        if (isLinkArray && node.length > 1) {
            const ul = document.createElement('ul');
            ul.classList.add('glossary-list');
            node.forEach(child => {
                const li = document.createElement('li');
                renderStructuredContent(li, child, language, dictName, exporting);
                ul.appendChild(li);
            });
            parent.appendChild(ul);
            return;
        }
        
        node.forEach(child => renderStructuredContent(parent, child, language, dictName, exporting));
        return;
    }
    
    if (!node || typeof node !== 'object') {
        return;
    }
    
    if (node.type === 'structured-content') {
        const container = document.createElement('span');
        container.classList.add('structured-content');
        parent.appendChild(container);
        renderStructuredContent(container, node.content, language, dictName, exporting);
        return;
    }
    
    if (node.tag === 'img') {
        parent.appendChild(createDefinitionImage(node, dictName, exporting));
        return;
    }
    
    const tagName = node.tag || 'span';
    const element = document.createElement(tagName);
    element.classList.add(`gloss-sc-${tagName}`);
    let nextLanguage = language;
    
    if (node.href) {
        element.setAttribute('href', node.href);
        const isExternal = /^https?:\/\//i.test(node.href);
        element.onclick = async (e) => {
            e.preventDefault();
            e.stopPropagation();
            if (isExternal) {
                openExternalLink(node.href);
            } else {
                const i = node.href.indexOf('?');
                const query = i < 0 ? null : new URLSearchParams(node.href.slice(i + 1)).get('query');
                if (query) {
                    lookupRedirect(query);
                }
            }
        };
    }
    
    if (node.title) {
        element.setAttribute('title', node.title);
    }
    
    if (node.lang) {
        element.setAttribute('lang', node.lang);
        nextLanguage = node.lang;
    }
    
    if (node.data) {
        // this is necessary to fix formatting in dicts like daijisen
        for (const [k, v] of Object.entries(node.data)) {
            const isCJK = /^[\u3000-\u9FFF\uF900-\uFAFF]/.test(k);
            element.setAttribute(`data-sc${isCJK ? '' : '-'}${toKebabCase(k)}`, v);
        }
    }
    
    if (node.style) {
        setStructuredContentElementStyle(element, node.style);
    }
    
    if (node.content) {
        renderStructuredContent(element, node.content, nextLanguage, dictName, exporting);
    }
    
    if (node.colSpan) {
        element.setAttribute('colspan', node.colSpan);
    }
    
    if (node.rowSpan) {
        element.setAttribute('rowspan', node.rowSpan);
    }
    
    if (tagName === 'table') {
        const container = document.createElement('div');
        container.classList.add('gloss-sc-table-container');
        container.appendChild(element);
        parent.appendChild(container);
        return;
    }
    
    parent.appendChild(element);
}

function isPartOfSpeech(tag) {
    return POS_TAGS.has(tag) || tag.startsWith('v5');
}

function parseTags(raw) {
    return (raw || '').split(' ').filter(Boolean);
}

function createGlossaryTags(tags, className = 'glossary-tags') {
    if (!tags?.length) {
        return null;
    }
    return el('div', { className }, tags.map(tag => el('span', { className: 'glossary-tag', textContent: tag })));
}

function createDeinflectionTag(tag) {
    return el('span', {
        className: 'deinflection-tag',
        textContent: tag.name,
        'data-description': tag.description,
        onclick() {
            showDescription(this);
        }
    });
}

function createFrequencyGroup(freqGroup) {
    const values = freqGroup.frequencies.map(f => f.displayValue || f.value).join(', ');
    return el('span', { className: 'frequency-group', 'data-details': freqGroup.dictionary }, [
        el('span', { className: 'frequency-dict-label' }, [
            el('span', { className: 'frequency-dict-label-text', textContent: freqGroup.dictionary })
        ]),
        el('span', { className: 'frequency-values', textContent: values })
    ]);
}

function createHarmonicFrequencyTag(frequencies) {
    const rank = getFrequencyHarmonicRank(frequencies);
    return el('span', { className: 'frequency-group harmonic-frequency' }, [
        el('span', { className: 'frequency-dict-label' }, [
            el('span', { className: 'frequency-dict-label-text', 'data-bd-label': 'average', textContent: popupLabels.average })
        ]),
        el('span', { className: 'frequency-values', textContent: rank })
    ]);
}

// https://github.com/yomidevs/yomitan/blob/c0c3702963c22e0f39fdd2f03deef6b15558a7f5/ext/js/language/ja/japanese.js#L350
function isMoraPitchHigh(moraIndex, pitchAccentValue) {
    if (typeof pitchAccentValue === 'string') {
        return pitchAccentValue[moraIndex] === 'H';
    }
    switch (pitchAccentValue) {
        case 0: return (moraIndex > 0);
        case 1: return (moraIndex < 1);
        default: return (moraIndex > 0 && moraIndex < pitchAccentValue);
    }
}

// https://github.com/yomidevs/yomitan/blob/c0c3702963c22e0f39fdd2f03deef6b15558a7f5/ext/js/language/ja/japanese.js#L388
function getDownstepPositions(pitchString) {
    const downsteps = [];
    const moraCount = pitchString.length;
    for (let i = 0; i < moraCount; i++) {
        if (i > 0 && pitchString[i - 1] === 'H' && pitchString[i] === 'L') {
            downsteps.push(i);
        }
    }
    if (downsteps.length === 0) {
        downsteps.push(pitchString.startsWith('L') ? 0 : -1);
    }
    return downsteps;
}

function pitchPattern(position, moraCount) {
    if (typeof position === 'string') {
        return position;
    }
    let pattern = '';
    for (let i = 0; i <= moraCount; i++) {
        pattern += isMoraPitchHigh(i, position) ? 'H' : 'L';
    }
    return pattern;
}

// https://github.com/yomidevs/yomitan/blob/c0c3702963c22e0f39fdd2f03deef6b15558a7f5/ext/js/language/ja/japanese.js#L138
const DIACRITIC_MAPPING = (() => {
    const kana = 'うゔ-かが-きぎ-くぐ-けげ-こご-さざ-しじ-すず-せぜ-そぞ-ただ-ちぢ-つづ-てで-とど-はばぱひびぴふぶぷへべぺほぼぽワヷ-ヰヸ-ウヴ-ヱヹ-ヲヺ-カガ-キギ-クグ-ケゲ-コゴ-サザ-シジ-スズ-セゼ-ソゾ-タダ-チヂ-ツヅ-テデ-トド-ハバパヒビピフブプヘベペホボポ';
    const mapping = new Map();
    for (let i = 0, ii = kana.length; i < ii; i += 3) {
        const character = kana[i];
        const dakuten = kana[i + 1];
        const handakuten = kana[i + 2];
        mapping.set(dakuten, { character, type: 'dakuten' });
        if (handakuten !== '-') {
            mapping.set(handakuten, { character, type: 'handakuten' });
        }
    }
    return mapping;
})();

// https://github.com/yomidevs/yomitan/blob/c0c3702963c22e0f39fdd2f03deef6b15558a7f5/ext/js/language/ja/japanese.js#L573
function getKanaDiacriticInfo(character) {
    const info = DIACRITIC_MAPPING.get(character);
    return typeof info !== 'undefined' ? { character: info.character, type: info.type } : null;
}

// https://github.com/yomidevs/yomitan/blob/c0c3702963c22e0f39fdd2f03deef6b15558a7f5/ext/js/language/ja/japanese.js#L406
function getKanaMorae(text) {
    const morae = [];
    let i;
    for (const c of text) {
        if (SMALL_KANA_SET.has(c) && (i = morae.length) > 0) {
            morae[i - 1] += c;
        } else {
            morae.push(c);
        }
    }
    return morae;
}

// this might be unreliable
function isVerbOrAdjective(rules) {
    return rules?.some(tag => tag.startsWith('v') || tag.startsWith('adj-i')) ?? false;
}

// https://github.com/yomidevs/yomitan/blob/c0c3702963c22e0f39fdd2f03deef6b15558a7f5/ext/js/language/ja/japanese.js#L367
function getPitchCategory(text, pitchAccentValue, isVerbOrAdjective) {
    const pitchAccentDownstepPosition = typeof pitchAccentValue === 'string' ? getDownstepPositions(pitchAccentValue)[0] : pitchAccentValue;
    if (pitchAccentDownstepPosition === 0) {
        return 'heiban';
    }
    if (isVerbOrAdjective) {
        return pitchAccentDownstepPosition > 0 ? 'kifuku' : null;
    }
    if (pitchAccentDownstepPosition === 1) {
        return 'atamadaka';
    }
    if (pitchAccentDownstepPosition > 1) {
        const moraCount = getKanaMorae(text).length;
        return pitchAccentDownstepPosition >= moraCount ? 'odaka' : 'nakadaka';
    }
    return null;
}

// https://github.com/yomidevs/yomitan/blob/c0c3702963c22e0f39fdd2f03deef6b15558a7f5/ext/js/display/pronunciation-generator.js#L38
function createPitchHtml(reading, pitchValue, nasalPositions = [], devoicePositions = []) {
    const morae = getKanaMorae(reading);
    const nasalSet = new Set(nasalPositions);
    const devoiceSet = new Set(devoicePositions);
    const container = el('span', { className: 'pronunciation-text' });

    for (let i = 0; i < morae.length; i++) {
        const mora = morae[i];
        const isHigh = isMoraPitchHigh(i, pitchValue);
        const isHighNext = isMoraPitchHigh(i + 1, pitchValue);

        const moraSpan = el('span', {
            className: 'pronunciation-mora',
            'data-pitch': isHigh ? 'high' : 'low',
            'data-pitch-next': isHighNext ? 'high' : 'low'
        });
        
        if (nasalSet.has(i + 1)) {
            moraSpan.dataset.nasal = 'true';
            const characterInfo = getKanaDiacriticInfo(mora[0]);
            if (characterInfo !== null) {
                moraSpan.dataset.originalText = mora;
            }
            const group = el('span', { className: 'pronunciation-character-group' }, [
                el('span', { textContent: characterInfo !== null ? characterInfo.character : mora[0] }),
                el('span', { className: 'pronunciation-nasal-diacritic', textContent: '\u309a' }),
                el('span', { className: 'pronunciation-nasal-indicator' })
            ]);
            moraSpan.appendChild(group);
            if (mora.length > 1) {
                moraSpan.appendChild(document.createTextNode(mora.slice(1)));
            }
        } else {
            moraSpan.appendChild(document.createTextNode(mora));
        }
        
        if (devoiceSet.has(i + 1)) {
            moraSpan.dataset.devoice = 'true';
            moraSpan.appendChild(el('span', { className: 'pronunciation-devoice-indicator' }));
        }
        
        moraSpan.appendChild(el('span', { className: 'pronunciation-mora-line' }));
        container.appendChild(moraSpan);
    }
    
    return container;
}

// https://github.com/yomidevs/yomitan/blob/d9c3c4d09e6ccf62f4e0fa3cd32abef17b5b4084/ext/js/display/pronunciation-generator.js#L115
// https://github.com/yomidevs/yomitan/blob/d9c3c4d09e6ccf62f4e0fa3cd32abef17b5b4084/ext/css/display-pronunciation.css#L101
function createPronunciationGraph(morae, pitchPositions) {
    const ii = morae.length;
    
    const svgns = 'http://www.w3.org/2000/svg';
    const svg = document.createElementNS(svgns, 'svg');
    svg.setAttribute('xmlns', svgns);
    //
    svg.setAttribute('style', 'display:inline-block;vertical-align:middle;height:1.5em;');
    svg.setAttribute('focusable', 'false');
    svg.setAttribute('viewBox', `0 0 ${50 * (ii + 1)} 100`);
    
    if (ii <= 0) { return svg; }
    
    // https://github.com/yomidevs/yomitan/blob/d9c3c4d09e6ccf62f4e0fa3cd32abef17b5b4084/ext/js/display/pronunciation-generator.js#L317
    const createGraphCircle = (style, x, y, radius) => {
        const node = document.createElementNS(svgns, 'circle');
        node.setAttribute('style', style);
        node.setAttribute('cx', `${x}`);
        node.setAttribute('cy', `${y}`);
        node.setAttribute('r', radius);
        return node;
    };
    
    // https://github.com/yomidevs/yomitan/blob/d9c3c4d09e6ccf62f4e0fa3cd32abef17b5b4084/ext/js/display/pronunciation-generator.js#L290
    const addGraphDot = (x, y) => {
        // pronunciation-graph-dot
        svg.appendChild(createGraphCircle('stroke-width:5;fill:currentColor;stroke:currentColor;', x, y, '15'));
    };
    
    // https://github.com/yomidevs/yomitan/blob/d9c3c4d09e6ccf62f4e0fa3cd32abef17b5b4084/ext/js/display/pronunciation-generator.js#L290
    const addGraphDotDownstep = (x, y) => {
        // pronunciation-graph-dot-downstep1
        svg.appendChild(createGraphCircle('fill:none;stroke-width:5;stroke:currentColor;', x, y, '15'));
        // pronunciation-graph-dot-downstep2
        svg.appendChild(createGraphCircle('fill:currentColor;', x, y, '5'));
    };
    
    // https://github.com/yomidevs/yomitan/blob/d9c3c4d09e6ccf62f4e0fa3cd32abef17b5b4084/ext/js/display/pronunciation-generator.js#L301
    const addGraphTriangle = (x, y) => {
        const node = document.createElementNS(svgns, 'path');
        // pronunciation-graph-triangle
        node.setAttribute('style', 'fill:none;stroke-width:5;stroke:currentColor;');
        node.setAttribute('d', 'M0 13 L15 -13 L-15 -13 Z');
        node.setAttribute('transform', `translate(${x},${y})`);
        svg.appendChild(node);
    };
    
    const path1 = document.createElementNS(svgns, 'path');
    svg.appendChild(path1);
    
    const path2 = document.createElementNS(svgns, 'path');
    svg.appendChild(path2);
    
    const pathPoints = [];
    for (let i = 0; i < ii; ++i) {
        const highPitch = isMoraPitchHigh(i, pitchPositions);
        const highPitchNext = isMoraPitchHigh(i + 1, pitchPositions);
        const x = i * 50 + 25;
        const y = highPitch ? 25 : 75;
        if (highPitch && !highPitchNext) {
            addGraphDotDownstep(x, y);
        } else {
            addGraphDot(x, y);
        }
        pathPoints.push(`${x} ${y}`);
    }
    
    // pronunciation-graph-line
    path1.setAttribute('style', 'fill:none;stroke-width:5;stroke:currentColor;');
    path1.setAttribute('d', `M${pathPoints.join(' L')}`);
    
    pathPoints.splice(0, ii - 1);
    {
        const highPitch = isMoraPitchHigh(ii, pitchPositions);
        const x = ii * 50 + 25;
        const y = highPitch ? 25 : 75;
        addGraphTriangle(x, y);
        pathPoints.push(`${x} ${y}`);
    }
    
    // pronunciation-graph-line-tail
    path2.setAttribute('style', 'fill:none;stroke-width:5;stroke:currentColor;stroke-dasharray:5 5;');
    path2.setAttribute('d', `M${pathPoints.join(' L')}`);
    
    return svg;
}

function createPitchGroup(pitchData, reading) {
    const container = el('div', { className: 'pitch-group', 'data-details': pitchData.dictionary });
    container.appendChild(el('span', { className: 'pitch-dict-label' }, [
        el('span', { className: 'pitch-dict-label-text', textContent: pitchData.dictionary })
    ]));
    
    const list = el('ul', { className: 'pitch-entries' });
    pitchData.pitches.forEach((accent) => {
        const li = el('li');
        const downsteps = typeof accent.position === 'string' ? getDownstepPositions(accent.position) : accent.position;
        li.appendChild(createPitchHtml(reading, accent.position, accent.nasal, accent.devoice));
        li.appendChild(document.createTextNode(` [${downsteps}]`));
        list.appendChild(li);
    });
    pitchData.transcriptions.forEach((transcription) => {
        const li = el('li');
        li.appendChild(document.createTextNode(transcription));
        list.appendChild(li);
    });
    container.appendChild(list);
    
    return container;
}

function createTags(entry) {
    const { deinflectionTrace, frequencies, pitches, reading, expression } = entry;
    const hasDeinflection = deinflectionTrace?.length;
    const hasFrequencies = frequencies?.length;
    const hasPitches = pitches?.length;
    
    if (!hasDeinflection && !hasFrequencies && !hasPitches && !window.showExpressionTags) {
        return null;
    }
    
    const container = el('div', { className: 'entry-tags' });
    
    if (window.showExpressionTags) {
        const exprRow = el('div', { className: 'tag-row expr-tag-row' });
        exprRow.appendChild(el('span', { className: 'expr-tag', textContent: expression }));
        if (reading && reading !== expression) {
            exprRow.appendChild(el('span', { className: 'expr-tag', textContent: reading }));
        }
        container.appendChild(exprRow);
    }
    
    if (hasDeinflection) {
        const deinflectionDiv = el('div', { className: 'tag-row' });
        deinflectionTrace.forEach(tag => deinflectionDiv.appendChild(createDeinflectionTag(tag)));
        container.appendChild(deinflectionDiv);
    }
    
    if (hasFrequencies) {
        if (window.harmonicFrequency) {
            const normalRow = el('div', { className: 'tag-row frequency-toggle', style: 'display:none' });
            frequencies.forEach(freq => normalRow.appendChild(createFrequencyGroup(freq)));
            
            const harmonicRow = el('div', { className: 'tag-row frequency-toggle' });
            harmonicRow.appendChild(createHarmonicFrequencyTag(frequencies));
            
            const toggle = () => {
                const swap = harmonicRow.style.display !== 'none';
                harmonicRow.style.display = swap ? 'none' : '';
                normalRow.style.display = swap ? '' : 'none';
                requestAnimationFrame(reportButtonRects);
            };
            
            normalRow.addEventListener('click', toggle);
            harmonicRow.addEventListener('click', toggle);
            container.appendChild(harmonicRow);
            container.appendChild(normalRow);
        } else {
            const freqContainer = el('div', { className: 'tag-row' });
            frequencies.forEach(freq => freqContainer.appendChild(createFrequencyGroup(freq)));
            container.appendChild(freqContainer);
        }
    }
    
    if (hasPitches) {
        const pitchContainer = el('div', { className: 'pitch-list' });
        if (window.deduplicatePitchAccents) {
            const moraCount = getKanaMorae(reading).length;
            const seen = new Set();
            pitches.forEach(pitch => {
                const unique = pitch.pitches.filter(accent => !seen.has(pitchPattern(accent.position, moraCount)));
                const transcriptions = pitch.transcriptions;
                if (unique.length > 0 || transcriptions.length > 0) {
                    unique.forEach(accent => seen.add(pitchPattern(accent.position, moraCount)));
                    pitchContainer.appendChild(createPitchGroup({ dictionary: pitch.dictionary, pitches: unique, transcriptions }, reading));
                }
            });
        } else {
            pitches.forEach(pitch => pitchContainer.appendChild(createPitchGroup(pitch, reading)));
        }
        container.appendChild(pitchContainer);
    }
    
    return container;
}

async function fetchAudioSources(template, expression, reading, profile = window.hoshiContentLanguage || 'ja') {
    let url = template
    .replace('{term}', encodeURIComponent(expression))
    .replace('{reading}', encodeURIComponent(reading));
    if (url.startsWith('local-audio://')) {
        url += `${url.includes('?') ? '&' : '?'}profile=${profile}`;
    }
    try {
        const response = await fetch(hoshiSchemeUrl('audio', `?url=${encodeURIComponent(url)}`));
        const data = await response.json();
        if (data.type !== 'audioSourceList') {
            return [];
        }
        
        return (data.audioSources || []).filter(source => source.url);
    } catch {
        return [];
    }
}

async function fetchAudioUrl(expression, reading, profile = window.hoshiContentLanguage || 'ja') {
    const sources = window.audioSources;
    if (!sources?.length) {
        return null;
    }
    
    for (const source of sources) {
        const entries = await fetchAudioSources(source.url, expression, reading, profile);
        if (entries.length) {
            return entries[0].url;
        }
    }
    return null;
}

async function fetchAudioList(entryIndex) {
    const profile = window.hoshiContentLanguage || 'ja';
    const cache = audioLists;
    if (cache[entryIndex]) {
        return cache[entryIndex];
    }
    const entry = window.lookupEntries?.[entryIndex];
    const sources = window.audioSources;
    if (!entry || !sources?.length) {
        return [];
    }
    
    const list = [];
    const seen = new Set();
    for (const source of sources) {
        const entries = await fetchAudioSources(source.url, entry.expression, entry.reading, profile);
        for (const item of entries) {
            if (seen.has(item.url)) continue;
            seen.add(item.url);
            list.push({
                sourceName: source.name,
                name: item.name,
                url: item.url
            });
        }
    }
    cache[entryIndex] = list;
    return list;
}

async function getAudioMenu(entryIndex) {
    const list = await fetchAudioList(entryIndex);
    const counts = {};
    return {
        names: list.map(item => {
            const source = item.sourceName === 'Local' ? popupLabels.local : item.sourceName || popupLabels.audio;
            const name = item.name ? `${source}: ${item.name}` : source;
            counts[name] = (counts[name] || 0) + 1;
            return counts[name] > 1 ? `${name} ${counts[name]}` : name;
        }),
        selected: list.findIndex(item => item.url === audioUrls[entryIndex])
    };
}

function playWordAudio(audioUrl) {
    const playHandler = window.webkit?.messageHandlers?.playWordAudio;
    if (!playHandler) {
        return false;
    }
    
    try {
        playHandler.postMessage({ url: audioUrl });
        return true;
    } catch {
        return false;
    }
}

function reportButtonRects() {
    if (window.__hasButtonRectsConsumer === false) {
        return;
    }
    const rects = [...document.querySelectorAll('.button-slot:not([hidden])')].map(slot => {
        const rect = slot.getBoundingClientRect();
        return {
            kind: slot.dataset.kind,
            entryIndex: Number(slot.dataset.entryIndex),
            slotIndex: Number(slot.dataset.slotIndex),
            x: rect.left + window.scrollX,
            y: rect.top + window.scrollY,
            width: rect.width,
            height: rect.height,
            state: slot.dataset.state || 'default',
            enabled: slot.dataset.enabled !== 'false'
        };
    });
    webkit.messageHandlers.buttonRects.postMessage(rects);
}

function createButtonSlot(kind, entryIndex, slotIndex, enabled = true, hidden = false) {
    const slot = el('span', {
        className: 'button-slot',
        hidden,
        'data-kind': kind,
        'data-entry-index': entryIndex,
        'data-slot-index': slotIndex,
        'data-enabled': String(enabled)
    });
    updateSlotTitle(slot);
    return slot;
}

function getButtonSlot(kind, entryIndex, slotIndex) {
    return document.querySelector(`.button-slot[data-kind="${kind}"][data-entry-index="${entryIndex}"][data-slot-index="${slotIndex}"]`);
}

function getButtonSlots(kind, entryIndex) {
    return [...document.querySelectorAll(`.button-slot[data-kind="${kind}"][data-entry-index="${entryIndex}"]`)];
}

function updateButtonSlot(slot, changes) {
    if (!slot || !slot.isConnected) { return; }
    if ('state' in changes) { slot.dataset.state = changes.state; updateSlotTitle(slot); }
    if ('enabled' in changes) { slot.dataset.enabled = String(changes.enabled); }
    if ('hidden' in changes) { slot.hidden = changes.hidden; }
    requestAnimationFrame(reportButtonRects);
}

async function playEntryAudio(entryIndex, sourceIndex = null) {
    const entry = window.lookupEntries?.[entryIndex];
    if (!entry) { return; }
    const generation = renderGeneration;
    const cache = audioUrls;
    const audioSlot = getButtonSlots('audio', entryIndex)[0];
    
    let url = cache[entryIndex];
    if (sourceIndex !== null) {
        url = (await fetchAudioList(entryIndex))[sourceIndex]?.url || null;
        if (generation !== renderGeneration || cache !== audioUrls) { return; }
        cache[entryIndex] = url;
    } else if (!url) {
        url = await fetchAudioUrl(entry.expression, entry.reading);
        if (generation !== renderGeneration || cache !== audioUrls) { return; }
        cache[entryIndex] = url;
    }
    if (generation !== renderGeneration || cache !== audioUrls) { return; }
    if (!url || !playWordAudio(url)) {
        updateButtonSlot(audioSlot, { state: 'error' });
        setTimeout(() => updateButtonSlot(audioSlot, { state: 'default' }), 1500);
    }
}

function duplicateFields(entry) {
    const readings = (entry.pitches || []).flatMap(pitch => pitch.transcriptions || [])
        .map(value => value.trim()).filter(Boolean);
    return {
        '{expression}': entry.expression,
        '{reading}': entry.reading || '',
        '{ipa}': [...new Set(readings)].join(', ') || entry.reading || ''
    };
}

function applyDuplicateResults(entryIndex, results) {
    getButtonSlots('mine', entryIndex).forEach(slot => {
        const i = Number(slot.dataset.slotIndex);
        const isDuplicate = results?.[i] === true;
        const isValidFormat = window.validFormatFlags[i];
        updateButtonSlot(slot, {
            state: isDuplicate ? 'duplicate' : 'default',
            enabled: isValidFormat && !(isDuplicate && window.duplicateBehavior === 'prevent')
        });
        updateButtonSlot(getButtonSlot('note', entryIndex, i), {
            hidden: !isDuplicate || window.disableShowNotes
        });
    });
}

let pendingDupeIndices = new Set();
let dupeBatchTimer = null;
let dupeBatchGeneration = -1;

function scheduleDuplicateCheck(entryIndex) {
    if (!window.cardFormatCount) {
        return;
    }
    if (dupeBatchGeneration !== renderGeneration) {
        if (dupeBatchTimer !== null) {
            cancelAnimationFrame(dupeBatchTimer);
            dupeBatchTimer = null;
        }
        pendingDupeIndices.clear();
        dupeBatchGeneration = renderGeneration;
    }
    pendingDupeIndices.add(entryIndex);
    if (dupeBatchTimer !== null) {
        return;
    }
    const generation = renderGeneration;
    dupeBatchTimer = requestAnimationFrame(() => {
        dupeBatchTimer = null;
        if (generation !== renderGeneration) {
            return;
        }
        const indices = [...pendingDupeIndices];
        pendingDupeIndices.clear();
        checkDuplicatesBatch(indices, 0);
    });
}

async function checkDuplicatesBatch(indices, attempt = 0) {
    if (!window.cardFormatCount || !indices.length) {
        return;
    }
    const generation = renderGeneration;
    const validIndices = [];
    const payload = [];
    for (const idx of indices) {
        const entry = window.lookupEntries?.[idx];
        if (!entry) continue;
        validIndices.push(idx);
        payload.push(duplicateFields(entry));
    }
    if (!validIndices.length) {
        return;
    }

    const batchHandler = webkit.messageHandlers.duplicateCheckBatch;
    if (!batchHandler) {
        for (const idx of validIndices) {
            checkDuplicates(idx, attempt);
        }
        return;
    }

    let results;
    try {
        results = await batchHandler.postMessage(payload);
    } catch {
        if (generation !== renderGeneration) { return; }
        for (const idx of validIndices) {
            getButtonSlots('mine', idx).forEach(slot => {
                updateButtonSlot(slot, { state: 'error', enabled: false });
            });
        }
        if (attempt < 3) {
            const delay = Math.min(2000 * (2 ** attempt), 15000);
            setTimeout(() => {
                if (generation === renderGeneration) {
                    checkDuplicatesBatch(validIndices, attempt + 1);
                }
            }, delay);
        }
        return;
    }
    if (generation !== renderGeneration || !Array.isArray(results)) {
        return;
    }
    validIndices.forEach((idx, pos) => applyDuplicateResults(idx, results[pos]));
}

async function checkDuplicates(entryIndex, attempt = 0) {
    if (!window.cardFormatCount) {
        return;
    }
    const entry = window.lookupEntries?.[entryIndex];
    if (!entry) {
        return;
    }

    const generation = renderGeneration;
    let results;
    try {
        results = await webkit.messageHandlers.duplicateCheck.postMessage(duplicateFields(entry));
    } catch {
        if (generation !== renderGeneration) { return; }
        getButtonSlots('mine', entryIndex).forEach(slot => {
            updateButtonSlot(slot, { state: 'error', enabled: false });
        });
        if (attempt < 3) {
            const delay = Math.min(2000 * (2 ** attempt), 15000);
            setTimeout(() => {
                if (generation === renderGeneration) { checkDuplicates(entryIndex, attempt + 1); }
            }, delay);
        }
        return;
    }
    if (generation !== renderGeneration || results === null) {
        return;
    }
    applyDuplicateResults(entryIndex, results);
}

function recheckDuplicates() {
    const indices = [...new Set(
        [...document.querySelectorAll('.button-slot[data-kind="mine"]')]
            .map(slot => Number(slot.dataset.entryIndex))
    )];
    if (indices.length) {
        checkDuplicatesBatch(indices, 0);
    }
}

async function mineEntryAtIndex(entryIndex, slotIndex) {
    const entry = window.lookupEntries?.[entryIndex];
    if (!entry) { return; }
    const { expression, reading, frequencies, pitches, rules, matched } = entry;
    
    lastSelection = window.getSelection()?.toString() || '';
    getButtonSlots('mine', entryIndex).forEach(slot => updateButtonSlot(slot, { enabled: false }));
    
    const generation = renderGeneration;
    await mineEntry(expression, reading, frequencies, pitches, rules, matched, entryIndex, lastSelection, slotIndex).catch(() => false);
    if (generation === renderGeneration) { await checkDuplicates(entryIndex); }
}

async function advancedMineEntryAtIndex(entryIndex, slotIndex = 0) {
    const entry = window.lookupEntries?.[entryIndex];
    if (!entry || !webkit.messageHandlers.advancedMineEntry) { return; }
    const { expression, reading, frequencies, pitches, rules, matched } = entry;
    const selectionText = window.getSelection()?.toString() || '';
    const generation = renderGeneration;
    const [payload, rawAudioList] = await Promise.all([
        buildMinePayload(expression, reading, frequencies, pitches, rules, matched, entryIndex, selectionText, slotIndex, true),
        window.audioSources?.length ? fetchAudioList(entryIndex).catch(() => []) : Promise.resolve([]),
    ]);
    if (!payload || generation !== renderGeneration) { return; }
    const counts = {};
    const audioOptions = (rawAudioList || [])
        .filter((item) => item && item.url)
        .map((item) => {
            const source = item.sourceName === 'Local' ? popupLabels.local : item.sourceName || popupLabels.audio;
            const base = item.name ? `${source}: ${item.name}` : source;
            counts[base] = (counts[base] || 0) + 1;
            const name = counts[base] > 1 ? `${base} (${counts[base]})` : base;
            return { name, url: item.url };
        });
    if (!payload.audio && audioOptions.length > 0) {
        payload.audio = audioUrls[entryIndex] || audioOptions[0].url;
    }
    const ok = await webkit.messageHandlers.advancedMineEntry
        .postMessage({ content: payload, audioOptions })
        .catch(() => false);
    if (ok && generation === renderGeneration) {
        await checkDuplicates(entryIndex);
    }
}

let navigationIndex = null;

function focusEntry() {
    const container = document.getElementById('entries-container');
    const entry = container.querySelector(`.entry[data-entry-index="${navigationIndex}"]`);
    if (!entry) return;
    const top = entry.getBoundingClientRect().top - container.getBoundingClientRect().top + container.scrollTop;
    container.scrollTo({ top: navigationIndex === 0 ? 0 : top, behavior: 'smooth' });
}

function moveEntry(direction) {
    if (!window.entryCount || document.querySelector('.overlay')?.style.display === 'block') return;
    const container = document.getElementById('entries-container');
    let index = navigationIndex;
    if (index === null) {
        const top = container.getBoundingClientRect().top;
        const entries = container.querySelectorAll('.entry[data-entry-index]');
        const first = Array.from(entries).find(entry => entry.getBoundingClientRect().bottom > top + 1);
        index = Number(first?.dataset.entryIndex ?? 0);
    }
    const target = Math.max(0, Math.min(window.entryCount - 1, index + direction));
    if (target === navigationIndex) return;
    navigationIndex = target;
    focusEntry();
}

document.addEventListener('pointerdown', () => navigationIndex = null);

let hoveredEntry = null;
document.addEventListener('mouseover', e => {
    hoveredEntry = e.target.closest?.('.entry') ?? hoveredEntry;
});

function runEntryAction(action, slotIndex) {
    if (action === 'previous' || action === 'next') {
        moveEntry(action === 'previous' ? -1 : 1);
        return;
    }
    const entryIndex = hoveredEntry?.isConnected ? Number(hoveredEntry.dataset.entryIndex) : 0;
    if (action === 'audio') { playEntryAudio(entryIndex); return; }
    const slot = getButtonSlot('mine', entryIndex, slotIndex);
    if (slot && slot.dataset.enabled !== 'false') { mineEntryAtIndex(entryIndex, slotIndex); }
}

function showNotesAtIndex(entryIndex, slotIndex) {
    const entry = window.lookupEntries?.[entryIndex];
    if (!entry) { return; }
    webkit.messageHandlers.showNotes.postMessage({
        ...duplicateFields(entry),
        slotIndex: String(slotIndex)
    });
}

function createEntryHeader(entry, idx) {
    const { expression, reading } = entry;
    const header = el('div', { className: 'entry-header' });
    
    const expressionSpan = el('span', { className: 'expression' });
    let needsScroll = false;
    if (reading && reading !== expression) {
        needsScroll = buildFuriganaEl(expressionSpan, expression, reading);
    } else {
        expressionSpan.append(...wrapKanji(expression));
    }
    
    // empty placeholder to reserve space even when no ruby is present
    if (!expressionSpan.querySelector('rt')) {
        const zwsp = String.fromCharCode(0x200b);
        expressionSpan.appendChild(el('ruby', {}, [zwsp, el('rt', { className: 'hidden', textContent: zwsp })]));
    }
    
    const buttonsContainer = el('div', { className: 'header-buttons' });
    for (let slotIndex = 0; slotIndex < window.cardFormatCount; slotIndex++) {
        const mineSlot = createButtonSlot('mine', idx, slotIndex, false);
        const noteSlot = createButtonSlot('note', idx, slotIndex, true, true);
        if (slotIndex === 0) {
            buttonsContainer.appendChild(noteSlot);
            buttonsContainer.appendChild(mineSlot);
        } else {
            noteSlot.dataset.placement = 'above';
            const wrapper = el('span', { className: 'button-pair' });
            wrapper.appendChild(noteSlot);
            wrapper.appendChild(mineSlot);
            buttonsContainer.appendChild(wrapper);
        }
    }
    if (window.cardFormatCount > 0) {
        buttonsContainer.appendChild(createButtonSlot('mine-edit', idx, 0, true));
    }
    scheduleDuplicateCheck(idx);
    
    if (window.audioSources?.length) {
        buttonsContainer.appendChild(createButtonSlot('audio', idx, null));
    }
    
    header.appendChild(buttonsContainer);
    requestAnimationFrame(reportButtonRects);
    if (needsScroll) {
        const expressionScroll = el('div', { className: 'expression-scroll' });
        expressionScroll.appendChild(expressionSpan);
        header.appendChild(expressionScroll);
    } else {
        header.appendChild(expressionSpan);
    }
    
    return header;
}

function createGlossarySection(dictName, contents, isFirst, entryIdx) {
    const details = el('details', { className: 'glossary-group', 'data-dictionary': dictName });
    const collapsed = window.collapseMode === 'Collapse All'
    || (window.collapseMode === 'Custom' && window.collapsedDictionaries.includes(dictName));
    details.open = !collapsed || (window.expandFirstDictionary && isFirst);
    
    const summary = el('summary', { className: 'dict-label' });
    summary.appendChild(el('span', { className: 'dict-name', textContent: dictName }));
    let timer = null, longPressed = false;
    const toggleSelection = () => {
        longPressed = true;
        const selected = selectedDictionaries[entryIdx];
        selected?.label.classList.remove('selected');
        if (selected?.name === dictName) {
            delete selectedDictionaries[entryIdx];
        } else {
            selectedDictionaries[entryIdx] = { name: dictName, label: summary };
            summary.classList.add('selected');
        }
    };
    summary.addEventListener('pointerdown', () => {
        longPressed = false;
        timer = setTimeout(toggleSelection, 400);
    });
    summary.addEventListener('pointerup', () => {
        clearTimeout(timer);
        if (!longPressed) {
            details.open = !details.open;
        }
    });
    summary.addEventListener('pointercancel', () => { clearTimeout(timer); });
    summary.addEventListener('click', (e) => e.preventDefault());
    details.appendChild(summary);
    
    const dictWrapper = document.createElement('div');
    dictWrapper.setAttribute('data-dictionary', dictName);
    ensureHeadDictStyle(dictName, window.dictionaryStyles?.[dictName] ?? '');
    details.appendChild(dictWrapper);

    let materialized = false;
    const materialize = () => {
        if (materialized) return;
        materialized = true;
        const termTags = [...new Set(parseTags(contents[0]?.termTags))];
        const renderContent = (parent, content) => {
            try {
                renderStructuredContent(parent, JSON.parse(content), null, dictName);
            } catch {
                renderStructuredContent(parent, content, null, dictName);
            }
        };

        const termTagsRow = createGlossaryTags(termTags);
        if (termTagsRow) {
            dictWrapper.appendChild(termTagsRow);
        }

        if (contents.length > 1) {
            const ol = el('ol');
            let prevTags = null;
            contents.forEach((item) => {
                const li = el('li');
                const parsedTags = parseTags(item.definitionTags).filter(tag => !NUMERIC_TAG.test(tag));
                const posTags = [...new Set(parsedTags.filter(isPartOfSpeech))].sort();
                const currentTags = JSON.stringify(posTags);
                const filteredTags = parsedTags.filter(tag => !isPartOfSpeech(tag) || !(prevTags !== null && prevTags === currentTags));
                const tags = createGlossaryTags(filteredTags);
                if (tags) {
                    li.appendChild(tags);
                }
                const content = el('div', { className: 'glossary-content' });
                renderContent(content, item.content);
                li.appendChild(content);
                ol.appendChild(li);
                prevTags = currentTags;
            });
            dictWrapper.appendChild(ol);
        } else {
            contents.forEach((item) => {
                const wrapper = el('div');
                const tags = createGlossaryTags(parseTags(item.definitionTags).filter(tag => !NUMERIC_TAG.test(tag)));
                if (tags) {
                    wrapper.appendChild(tags);
                }
                const content = el('div', { className: 'glossary-content' });
                renderContent(content, item.content);
                wrapper.appendChild(content);
                dictWrapper.appendChild(wrapper);
            });
        }

        if (window.hoshiContentLanguage === 'en') {
            enhanceEnglishSensePicker(details, summary, dictWrapper, dictName, entryIdx);
        }
        scheduleMasonry();
    };

    details.addEventListener('toggle', () => {
        if (details.open) {
            materialize();
        }
    });

    if (details.open) {
        materialize();
    }
    return details;
}

function collectEnglishSenseNodes(dictWrapper) {
    const candidates = [];
    const seen = new Set();
    const pushIfValid = (node) => {
        if (!node || seen.has(node)) return;
        const text = (node.textContent || '').replace(/\s+/g, ' ').trim();
        if (text.length < 3) return;
        seen.add(node);
        candidates.push(node);
    };
    const glossaryLists = dictWrapper.querySelectorAll('[data-sc-content="glossary"] > li, .glossary-content > ol > li, .glossary-content > ul > li');
    if (glossaryLists.length > 0) {
        glossaryLists.forEach(pushIfValid);
    }
    if (candidates.length === 0) {
        dictWrapper.querySelectorAll(':scope > ol > li').forEach(pushIfValid);
    }
    if (candidates.length === 0) {
        dictWrapper.querySelectorAll('.glossary-content').forEach(pushIfValid);
    }
    return candidates;
}

function serializeSelectedSenseHtml(senseNode, dictName) {
    const clone = senseNode.cloneNode(true);
    clone.querySelectorAll('.bd-sense-pick').forEach((b) => b.remove());
    clone.classList.remove('bd-sense-item', 'bd-sense-selected', 'bd-sense-flash');
    const styleText = window.dictionaryStyles?.[dictName] ?? '';
    const styleTag = styleText
        ? `<style>:where(div)[data-dictionary="${escapeCssAttr(dictName)}"] { ${styleText} }</style>`
        : '';
    return `<div class="yomitan-glossary"><div data-dictionary="${escapeHtmlAttr(dictName)}">${styleTag}${clone.innerHTML}</div></div>`;
}

function extractSensePreview(node) {
    const walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT, {
        acceptNode: (n) => n.parentElement?.closest?.('.bd-sense-pick')
            ? NodeFilter.FILTER_REJECT
            : NodeFilter.FILTER_ACCEPT,
    });
    let text = '';
    let cur;
    while ((cur = walker.nextNode()) && text.length < 200) {
        text += cur.textContent;
    }
    return text.replace(/\s+/g, ' ').trim().slice(0, 140);
}

function openSenseDirectoryOverlay(dictName, details, senseNodes) {
    document.getElementById('bd-sense-dir-overlay')?.remove();
    const overlay = el('div', { id: 'bd-sense-dir-overlay' });
    const header = el('div', { className: 'bd-sense-dir-header' });
    const input = el('input', { type: 'search', placeholder: directoryPlaceholder(dictName, senseNodes.length) });
    input.dataset.dictionary = dictName;
    input.dataset.count = String(senseNodes.length);
    const closeBtn = el('button', { type: 'button', title: popupLabels.close, className: 'bd-sense-dir-close', textContent: '✕' });
    closeBtn.addEventListener('click', () => overlay.remove());
    header.append(input, closeBtn);

    const list = el('div', { className: 'bd-sense-dir-list' });
    const items = senseNodes.map((node, index) => {
        const preview = extractSensePreview(node);
        return { index, node, preview, lower: preview.toLowerCase() };
    });

    const renderList = (q) => {
        list.innerHTML = '';
        const needle = q.trim().toLowerCase();
        for (const item of items) {
            if (needle && !item.lower.includes(needle) && String(item.index + 1) !== needle) continue;
            const row = el('button', { type: 'button', className: 'bd-sense-dir-row' });
            row.append(
                el('span', { className: 'bd-sense-dir-num', textContent: `${item.index + 1}.` }),
                el('span', { textContent: item.preview }),
            );
            row.addEventListener('click', () => {
                overlay.remove();
                details.open = true;
                item.node.scrollIntoView({ behavior: 'smooth', block: 'center' });
                item.node.classList.add('bd-sense-flash');
                setTimeout(() => item.node.classList.remove('bd-sense-flash'), 900);
            });
            list.appendChild(row);
        }
        if (!list.childElementCount) {
            list.appendChild(el('div', { 'data-bd-label': 'noMatches', textContent: popupLabels.noMatches }));
        }
    };
    input.addEventListener('input', () => renderList(input.value));
    input.addEventListener('keydown', (e) => {
        if (e.key === 'Escape') {
            e.stopPropagation();
            overlay.remove();
        }
    });
    renderList('');
    overlay.append(header, list);
    document.body.appendChild(overlay);
    input.focus();
}

function enhanceEnglishSensePicker(details, summary, dictWrapper, dictName, entryIdx) {
    const senses = collectEnglishSenseNodes(dictWrapper);
    if (senses.length === 0) return;
    window.belldandySelectedSenses = window.belldandySelectedSenses || {};

    senses.forEach((senseNode, i) => {
        senseNode.classList.add('bd-sense-item');
        const btn = el('button', {
            type: 'button',
            className: 'bd-sense-pick',
            textContent: String(i + 1),
            title: popupLabels.select,
            'aria-pressed': 'false',
        });
        btn.addEventListener('pointerdown', (e) => e.stopPropagation());
        btn.addEventListener('mouseup', (e) => e.stopPropagation());
        btn.addEventListener('click', (e) => {
            e.preventDefault();
            e.stopPropagation();
            const entryRoot = details.closest('.entry');
            const alreadySelected = senseNode.classList.contains('bd-sense-selected');
            entryRoot?.querySelectorAll('.bd-sense-item.bd-sense-selected').forEach((node) => {
                node.classList.remove('bd-sense-selected');
                updateSenseTitle(node.querySelector('.bd-sense-pick'));
            });
            if (alreadySelected) {
                delete window.belldandySelectedSenses[entryIdx];
            } else {
                senseNode.classList.add('bd-sense-selected');
                updateSenseTitle(btn);
                window.belldandySelectedSenses[entryIdx] = serializeSelectedSenseHtml(senseNode, dictName);
            }
        });
        senseNode.insertBefore(btn, senseNode.firstChild);
    });

    if (senses.length >= 6) {
        const dirBtn = el('button', {
            type: 'button',
            className: 'bd-sense-dir-btn',
            textContent: `≡ ${senses.length}`,
            title: popupLabels.directory,
        });
        dirBtn.addEventListener('pointerdown', (e) => e.stopPropagation());
        dirBtn.addEventListener('pointerup', (e) => e.stopPropagation());
        dirBtn.addEventListener('click', (e) => {
            e.preventDefault();
            e.stopPropagation();
            openSenseDirectoryOverlay(dictName, details, senses);
        });
        summary.appendChild(dirBtn);
    }
}

const backStack = [];
const forwardStack = [];

async function lookupRedirect(query, scrollTop = 0) {
    let resume;
    const pause = new Promise(r => resume = r);
    renderPause = pause;
    try {
        const result = await webkit.messageHandlers.lookupRedirect.postMessage(query);
        const { count, entries, styles } = result || { count: 0, entries: [], styles: {} };
        if (count) {
            redirect(count, scrollTop, entries, styles);
        }
        return entries?.[0];
    } finally {
        resume();
        if (renderPause === pause) {
            renderPause = null;
        }
    }
}

function redirect(count, scrollTop = 0, entries, styles) {
    backStack.push(snapshot());
    forwardStack.length = 0;
    window.__entries = entries;
    window.lookupEntries = entries;
    window.entryCount = count;
    window.dictionaryStyles = { ...(window.dictionaryStyles || {}), ...(styles || {}) };
    window.syncDictionaryStyles?.(styles);
    audioUrls = {};
    audioLists = {};
    selectedDictionaries = {};
    window.belldandySelectedSenses = {};
    document.getElementById('bd-sense-dir-overlay')?.remove();
    document.getElementById('entries-container').innerHTML = '';
    reportButtonRects();
    window.renderPopup();
    requestAnimationFrame(() => {
        document.getElementById('entries-container').scrollTop = scrollTop;
        requestAnimationFrame(() => {
            document.getElementById('entries-container').scrollTop = scrollTop;
        });
    });
}

function buildKanjiEntry(data) {
    const entry = el('div', { className: 'entry kanji-entry' });
    
    const header = el('div', { className: 'entry-header' });
    header.appendChild(el('span', { className: 'kanji', textContent: data.character }));
    entry.appendChild(header);
    
    const glossarySections = el('div', { className: 'glossary-sections' });
    glossarySections.classList.toggle('single-section', data.entries.length === 1);
    entry.appendChild(glossarySections);
    
    data.entries.forEach(e => {
        const details = el('details', { className: 'glossary-group', open: true });
        
        const summary = el('summary', { className: 'dict-label' });
        summary.appendChild(el('span', { className: 'dict-name', textContent: e.dictName }));
        details.appendChild(summary);
        
        const dictWrapper = el('div', { 'data-dictionary': e.dictName });
        const content = el('div', { className: 'glossary-content' });
        if (e.onyomi) {
            content.appendChild(el('div', {}, [
                el('span', { className: 'kanji-reading-label', 'data-bd-label': 'onReading', textContent: popupLabels.onReading }),
                document.createTextNode(e.onyomi)
            ]));
        }
        if (e.kunyomi) {
            content.appendChild(el('div', {}, [
                el('span', { className: 'kanji-reading-label', 'data-bd-label': 'kunReading', textContent: popupLabels.kunReading }),
                document.createTextNode(e.kunyomi)
            ]));
        }
        if (e.meanings.length) {
            if (e.onyomi || e.kunyomi) {
                content.appendChild(el('hr', { className: 'kanji-separator' }));
            }
            content.appendChild(el('ul', {}, e.meanings.map(m => el('li', { textContent: m }))));
        }
        dictWrapper.appendChild(content);
        details.appendChild(dictWrapper);
        glossarySections.appendChild(details);
    });
    
    return entry;
}

function redirectKanji(data) {
    backStack.push(snapshot());
    forwardStack.length = 0;
    renderGeneration++;
    parent.postMessage({ hoshi: 'dupecheck-reset' }, '*');
    navigationIndex = null;
    window.__entries = [];
    window.lookupEntries = undefined;
    window.entryCount = 0;
    audioUrls = {};
    audioLists = {};
    selectedDictionaries = {};
    window.belldandySelectedSenses = {};
    document.getElementById('bd-sense-dir-overlay')?.remove();
    const container = document.getElementById('entries-container');
    container.innerHTML = '';
    const entry = buildKanjiEntry(data);
    container.appendChild(entry);
    observeMasonry(entry.querySelector('.glossary-sections'));
    reportButtonRects();
    requestAnimationFrame(() => {
        document.getElementById('entries-container').scrollTop = 0;
        requestAnimationFrame(() => {
            document.getElementById('entries-container').scrollTop = 0;
        });
    });
}

function snapshot() {
    const container = document.getElementById('entries-container');
    return {
        nodes: [...container.childNodes],
        scrollTop: container.scrollTop,
        navigationIndex,
        rawEntries: window.__entries,
        lookupEntries: window.lookupEntries,
        entryCount: window.entryCount,
        dictionaryStyles: { ...(window.dictionaryStyles || {}) },
        selectedDictionaries: { ...selectedDictionaries },
        selectedSenses: { ...(window.belldandySelectedSenses || {}) },
    };
}

function restore(s) {
    renderGeneration++;
    parent.postMessage({ hoshi: 'dupecheck-reset' }, '*');
    const container = document.getElementById('entries-container');
    navigationIndex = s.navigationIndex;
    container.replaceChildren(...s.nodes);
    refreshPopupLabels();
    window.__entries = s.rawEntries ?? s.lookupEntries ?? [];
    window.lookupEntries = s.lookupEntries;
    window.entryCount = s.entryCount;
    window.dictionaryStyles = { ...(s.dictionaryStyles || {}) };
    window.syncDictionaryStyles?.(window.dictionaryStyles);
    audioUrls = {};
    audioLists = {};
    selectedDictionaries = { ...(s.selectedDictionaries || {}) };
    window.belldandySelectedSenses = { ...(s.selectedSenses || {}) };
    document.getElementById('bd-sense-dir-overlay')?.remove();
    const trailing = container.querySelectorAll('.entry[data-entry-index]:not([data-complete="1"])');
    trailing.forEach((node) => {
        if (node.previousElementSibling?.tagName === 'HR') {
            node.previousElementSibling.remove();
        }
        node.remove();
    });
    const renderedEntries = container.querySelectorAll('.entry[data-entry-index]').length;
    if (window.entryCount > renderedEntries) {
        window.renderPopup(renderedEntries);
    }
    recheckDuplicates();
    requestAnimationFrame(reportButtonRects);
    requestAnimationFrame(() => {
        container.scrollTop = s.scrollTop;
    });
}

function navigate(org, to) {
    if (!org.length) {
        return;
    }
    to.push(snapshot());
    restore(org.pop());
}
window.navigateBack = () => navigate(backStack, forwardStack);
window.navigateForward = () => navigate(forwardStack, backStack);

const MASONRY_GAP = 5;
const HAS_NATIVE_MASONRY = CSS.supports('display', 'grid-lanes');
let masonryRaf = null;
let masonryObserver = null;

function layoutMasonry() {
    if (!window.twoColumnLayout || HAS_NATIVE_MASONRY) {
        return;
    }
    const sections = [...document.querySelectorAll('#entries-container .glossary-sections:not(.single-section)')];
    // Phase 1: measure section widths and apply uniform column widths
    const layouts = sections.map(section => {
        const columnWidth = (section.clientWidth - MASONRY_GAP) / 2;
        const items = [...section.children];
        for (const item of items) {
            item.style.width = `${columnWidth}px`;
        }
        return { section, columnWidth, items };
    });
    // Phase 2: batch-read all item heights without intervening writes
    for (const entry of layouts) {
        entry.heights = entry.items.map(item => item.offsetHeight);
    }
    // Phase 3: batch-apply transforms and container heights
    for (const { section, columnWidth, items, heights } of layouts) {
        const columnHeights = [0, 0];
        items.forEach((item, idx) => {
            const column = columnHeights[0] <= columnHeights[1] ? 0 : 1;
            const x = column * (columnWidth + MASONRY_GAP);
            const y = columnHeights[column];
            item.style.transform = `translate(${x}px, ${y}px)`;
            item.style.visibility = 'visible';
            columnHeights[column] += heights[idx] + MASONRY_GAP;
        });
        section.style.height = `${Math.max(columnHeights[0], columnHeights[1]) - MASONRY_GAP}px`;
    }
}

function scheduleMasonry() {
    if (!window.twoColumnLayout || HAS_NATIVE_MASONRY || masonryRaf) {
        return;
    }
    masonryRaf = requestAnimationFrame(() => {
        masonryRaf = null;
        layoutMasonry();
        reportButtonRects();
    });
}

function observeMasonry(root) {
    if (!window.twoColumnLayout || HAS_NATIVE_MASONRY || root.classList.contains('single-section')) {
        return;
    }
    masonryObserver ??= new ResizeObserver(scheduleMasonry);
    [...root.children].forEach(item => masonryObserver.observe(item));
    scheduleMasonry();
}

window.addEventListener('resize', () => {
    requestAnimationFrame(reportButtonRects);
    scheduleMasonry();
});

document.addEventListener('toggle', () => requestAnimationFrame(reportButtonRects), true);

let renderGeneration = 0;
let renderPause = null;

window.renderPopup = function(startIndex = 0) {
    if (startIndex === 0) {
        navigationIndex = null;
        parent.postMessage({ hoshi: 'dupecheck-reset' }, '*');
    }
    const container = document.getElementById('entries-container');
    const generation = ++renderGeneration;
    if (!window.entryCount) {
        return;
    }

    (async () => {
        let frameStart = performance.now();
        for (let idx = startIndex; idx < window.entryCount; idx++) {
            await renderPause;
            if (generation !== renderGeneration) {
                return;
            }
            window.lookupEntries ??= [];
            if (!window.lookupEntries[idx]) {
                const entries = await webkit.messageHandlers.getEntries.postMessage({
                    start: idx,
                    count: Math.min(4, window.entryCount - idx)
                });
                if (generation !== renderGeneration) { return; }
                entries.forEach((entry, offset) => {
                    window.lookupEntries[idx + offset] = entry;
                });
            }
            const entry = window.lookupEntries[idx];
            if (!entry) {
                continue;
            }
            
            if (idx > 0) {
                container.appendChild(document.createElement('hr'));
            }
            
            const entryDiv = el('div', { className: 'entry', 'data-entry-index': idx });
            entryDiv.appendChild(createEntryHeader(entry, idx));
            
            if (window.audioEnableAutoplay && window.audioSources?.length && idx === 0) {
                setTimeout(() => {
                    if (generation === renderGeneration) {
                        playEntryAudio(idx);
                    }
                }, 70);
            }
            
            const tags = createTags(entry);
            if (tags) {
                entryDiv.appendChild(tags);
            }
            
            container.appendChild(entryDiv);
            
            const glossarySections = el('div', { className: 'glossary-sections' });
            entryDiv.appendChild(glossarySections);
            
            const grouped = new Map();
            entry.glossaries.forEach(g => {
                let list = grouped.get(g.dictionary);
                if (!list) {
                    list = [];
                    grouped.set(g.dictionary, list);
                }
                list.push({
                    content: g.content,
                    definitionTags: g.definitionTags,
                    termTags: g.termTags
                });
            });
            
            const dictNames = [...grouped.keys()];
            glossarySections.classList.toggle('single-section', dictNames.length === 1);
            for (let dictIdx = 0; dictIdx < dictNames.length; dictIdx++) {
                await renderPause;
                if (generation !== renderGeneration) {
                    return;
                }
                const dictName = dictNames[dictIdx];
                glossarySections.appendChild(createGlossarySection(dictName, grouped.get(dictName), dictIdx === 0, idx));
                if (performance.now() - frameStart > 8) {
                    scheduleMasonry();
                    await new Promise(r => requestAnimationFrame(r));
                    if (generation !== renderGeneration) {
                        return;
                    }
                    frameStart = performance.now();
                }
            }
            observeMasonry(glossarySections);
            entryDiv.dataset.complete = '1';
            if (navigationIndex === idx) {
                requestAnimationFrame(() => {
                    if (generation === renderGeneration && navigationIndex === idx) focusEntry();
                });
            }
        }
    })();
    
    if (window.twoColumnLayout && !document.getElementById('popup-two-column-layout')) {
        const layoutStyle = document.createElement('style');
        layoutStyle.id = 'popup-two-column-layout';
        layoutStyle.textContent = (HAS_NATIVE_MASONRY
                                   ? [
                                       `.glossary-sections { display: grid-lanes; grid-template-columns: minmax(0, 1fr) minmax(0, 1fr); gap: ${MASONRY_GAP}px; align-items: start; margin-top: calc(8px * var(--popup-scale)); }`,
                                       `.glossary-sections > .glossary-group { margin-top: 0; }`,
                                       `.glossary-sections.single-section { display: block; }`,
                                   ]
                                   : [
                                       `.glossary-sections { position: relative; margin-top: calc(8px * var(--popup-scale)); }`,
                                       `.glossary-sections > .glossary-group { margin-top: 0; }`,
                                       `.glossary-sections:not(.single-section) > .glossary-group { position: absolute; left: 0; top: 0; visibility: hidden; }`,
                                       `.glossary-sections.single-section { display: block; }`,
                                   ]
                                   ).join('\n');
        document.body.appendChild(layoutStyle);
    }
    
    if (window.compactGlossaries && !document.getElementById('popup-compact-glossaries')) {
        const glossaryStyle = document.createElement('style');
        glossaryStyle.id = 'popup-compact-glossaries';
        glossaryStyle.textContent = `
            body:not([data-profile="en"]) ul[data-sc-content="glossary"],
            body:not([data-profile="en"]) ol[data-sc-content="glossary"],
            body:not([data-profile="en"]) .glossary-list {
                list-style: none;
                padding-left: 0;
                margin: 0;
            }
            body:not([data-profile="en"]) ul[data-sc-content="glossary"] > li,
            body:not([data-profile="en"]) ol[data-sc-content="glossary"] > li,
            body:not([data-profile="en"]) .glossary-list > li {
                display: inline;
            }
            body:not([data-profile="en"]) ul[data-sc-content="glossary"] > li:not(:last-child)::after,
            body:not([data-profile="en"]) ol[data-sc-content="glossary"] > li:not(:last-child)::after,
            body:not([data-profile="en"]) .glossary-list > li:not(:last-child)::after {
                content: " | ";
                opacity: 0.6;
            }
        `;
        document.body.appendChild(glossaryStyle);
    }
    
    if (window.compactPitchAccents && !document.getElementById('popup-compact-pitch-accents')) {
        const pitchStyle = document.createElement('style');
        pitchStyle.id = 'popup-compact-pitch-accents';
        pitchStyle.textContent = `
            .pitch-entries, .pitch-entries > li { display: inline; }
            .pitch-entries > li { white-space: nowrap; }
            .pitch-entries > li:not(:last-child)::after { content: " | "; opacity: 0.6; white-space: normal; }
            .pitch-dict-label { margin-right: 4px; }
        `;
        document.body.appendChild(pitchStyle);
    }
    
    if (window.customCSS && !document.getElementById('popup-custom-css')) {
        const customStyle = document.createElement('style');
        customStyle.id = 'popup-custom-css';
        customStyle.textContent = window.customCSS;
        document.body.appendChild(customStyle);
    }
    
    if (container.clickAttached) {
        return;
    }
    container.clickAttached = true;
    const mac = navigator.userAgent.includes('Macintosh');
    const isSecondary = (e) => e.button === 2 || (mac && e.ctrlKey);
    let mouseDownAt = null;
    let secondaryLookup = false;
    container.addEventListener('mousedown', (e) => {
        mouseDownAt = { x: e.clientX, y: e.clientY };
        secondaryLookup = window.popupClickLookup === 'right' && isSecondary(e);
    });
    container.addEventListener('selectstart', (e) => {
        if (secondaryLookup) {
            e.preventDefault();
        }
    });
    const isLookupTarget = (target) => target?.closest('.glossary-content') || target?.closest('.expr-tag');
    const lookupAt = (e) => {
        if (
            mouseDownAt &&
            (Math.abs(e.clientX - mouseDownAt.x) > 4 || Math.abs(e.clientY - mouseDownAt.y) > 4)
        ) {
            return;
        }
        const pressed = window.pressedSelection;
        const hit = pressed && window.hoshiSelection.resolveLookupStart(
            window.hoshiSelection.getCharacterAtPoint(e.clientX, e.clientY),
        );
        if (hit && hit.node === pressed.startNode && hit.offset === pressed.startOffset) {
            return;
        }
        const maxScan = window.hoshiContentLanguage === 'en'
            ? Math.max(window.scanLength || 16, 48)
            : window.scanLength;
        const selected = window.hoshiSelection?.selectText(e.clientX, e.clientY, maxScan);
        if (!selected) {
            webkit.messageHandlers.tapOutside.postMessage(null);
        }
    };
    container.addEventListener('mouseup', (e) => {
        secondaryLookup = false;
        if (window.scanModifierHeld?.(e)) {
            return;
        }
        const button = isSecondary(e) ? 2 : e.button;
        const target = e.target?.nodeType === Node.TEXT_NODE ? e.target.parentElement : e.target;
        if (button === 0) {
            const kanjiTarget = target?.closest('.kanji-char');
            if (kanjiTarget) {
                webkit.messageHandlers.kanjiRedirect.postMessage(kanjiTarget.textContent).then(data => {
                    if (data) {
                        redirectKanji(data);
                    }
                });
                return;
            }
            if (target?.closest('summary')) {
                return;
            }
            if (!isLookupTarget(target)) {
                webkit.messageHandlers.tapOutside.postMessage(null);
                return;
            }
        }
        if (button === { left: 0, middle: 1, right: 2, back: 3, forward: 4 }[window.popupClickLookup] && isLookupTarget(target)) {
            lookupAt(e);
        }
    });
};
