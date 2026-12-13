'use strict';

const $ = (selector, root = document) => root.querySelector(selector);
const all = (selector, root = document) => [...root.querySelectorAll(selector)];
const reduced = matchMedia('(prefers-reduced-motion: reduce)');
const compact = matchMedia('(max-width: 970px)');
const header = $('.masthead');
const menu = $('.toggle');
const locale = $('.locale');
const languages = $('#languages');
const switcher = $('.switcher');
const tabs = all('[role="tab"]', switcher);
const screens = all('.screen');
const descriptions = all('.descriptions p');
const zoom = $('#zoom');
const player = $('#player');
const video = $('video', player);
let current = 0;

// The English strings stay in the document so downloads and copy work without a runtime.
const translations = [];
for (const [source, attribute] of [['data-hr', 'textContent'], ['data-aria-hr', 'ariaLabel'], ['data-alt-hr', 'alt']]) {
  for (const element of all('[' + source + ']')) {
    translations.push({element, attribute, en: element[attribute], hr: element.getAttribute(source)});
  }
}
function setLanguage(lang) {
  document.documentElement.lang = lang;
  toast.classList.remove('show');
  all('.copy.copied').forEach(button => button.classList.remove('copied'));
  document.title = lang === 'hr' ? 'Velor — Besplatan PDF čitač i uređivač za Windows' : 'Velor — Free PDF reader and editor for Windows';
  for (const entry of translations) entry.element[entry.attribute] = entry[lang];
  $('#current-lang').textContent = lang.toUpperCase();
  for (const track of video.textTracks) {
    track.mode = lang === 'hr' && track.language === lang ? 'showing' : 'disabled';
  }
  all('button', languages).forEach(button => button.setAttribute('aria-pressed', button.dataset.lang === lang));
  moveIndicator();
}

function showLanguages(open) {
  languages.hidden = !open;
  locale.setAttribute('aria-expanded', open);
}
function showMenu(open) {
  header.classList.toggle('open', open);
  menu.setAttribute('aria-expanded', open);
}
menu.addEventListener('click', event => {
  const opening = !header.classList.contains('open');
  showMenu(opening);
  if (opening && event.detail === 0) $('nav a').focus();
});
locale.addEventListener('click', () => showLanguages(languages.hidden));
all('button', languages).forEach(button => button.addEventListener('click', () => {
  const {lang} = button.dataset;
  setLanguage(lang);
  try { localStorage.setItem('velor-lang', lang); } catch {}
  showLanguages(false);
  locale.focus();
}));
document.addEventListener('click', event => {
  if (!event.target.closest('.language')) showLanguages(false);
  if (!event.target.closest('.toggle')) showMenu(false);
});
document.addEventListener('focusin', event => {
  if (!event.target.closest('.language')) showLanguages(false);
  if (!header.contains(event.target)) showMenu(false);
});
document.addEventListener('keydown', event => {
  if (event.key !== 'Escape') return;
  if (!languages.hidden) {
    showLanguages(false);
    locale.focus();
  } else if (header.classList.contains('open')) {
    showMenu(false);
    menu.focus();
  }
});
compact.addEventListener('change', () => showMenu(false));
const navLinks = all('nav a[href^="#"]').map(link => [link, $(link.hash)]);
let pending = false;
function updateHeader() {
  pending = false;
  header.classList.toggle('elevated', scrollY > 10);
  const marker = Math.min(innerHeight * .42, 350);
  for (const [link, section] of navLinks) {
    const rect = section.getBoundingClientRect();
    if (rect.top <= marker && rect.bottom > marker) link.setAttribute('aria-current', 'location');
    else link.removeAttribute('aria-current');
  }
}
window.addEventListener('scroll', () => {
  if (!pending) requestAnimationFrame(updateHeader);
  pending = true;
}, {passive: true});

// The preview, its enlarged view and keyboard navigation share the same selection.
function moveIndicator() {
  const active = tabs[current];
  switcher.style.setProperty('--x', active.offsetLeft + 'px');
  switcher.style.setProperty('--width', active.offsetWidth + 'px');
  switcher.classList.add('enhanced');
}
function updateZoom() {
  const image = $('img', screens[current]);
  const large = $('img', zoom);
  large.src = image.src;
  large.alt = image.alt;
  $('.browse span', zoom).textContent = tabs[current].textContent;
  // On narrow screens, open on the document or dialog and leave both edges pannable.
  const viewport = $('.blowup', zoom);
  const position = [.50, .47, .44, .50, .50][current];
  viewport.scrollTo((viewport.scrollWidth - viewport.clientWidth) * position, 0);
  if (!reduced.matches) large.animate([{opacity: .45}, {opacity: 1}], {duration: 230});
}
function selectTab(index, focus = false) {
  current = (index + tabs.length) % tabs.length;
  tabs.forEach((tab, i) => {
    const active = current === i;
    tab.setAttribute('aria-selected', active);
    tab.tabIndex = active ? 0 : -1;
    screens[i].hidden = descriptions[i].hidden = !active;
  });
  moveIndicator();
  if (zoom.open) updateZoom();
  if (focus) tabs[current].focus({preventScroll: true});
}
function browse(event) {
  const target = {ArrowLeft: current - 1, ArrowRight: current + 1, Home: 0, End: tabs.length - 1}[event.key];
  if (target === undefined) return;
  event.preventDefault();
  selectTab(target, !zoom.open);
}
tabs.forEach((button, i) => button.addEventListener('click', () => selectTab(i)));
switcher.addEventListener('keydown', browse);
zoom.addEventListener('keydown', browse);
$('.prev', zoom).addEventListener('click', () => selectTab(current - 1));
$('.next', zoom).addEventListener('click', () => selectTab(current + 1));
const resizeTabs = new ResizeObserver(moveIndicator);
tabs.forEach(tab => resizeTabs.observe(tab));
resizeTabs.observe(switcher);

const viewer = $('.viewer');
let start;
viewer.addEventListener('touchstart', event => {
  start = event.touches.length === 1 ? event.touches[0] : null;
}, {passive: true});
viewer.addEventListener('touchend', event => {
  if (!start || event.touches.length) return;
  const dx = event.changedTouches[0].clientX - start.clientX;
  const dy = event.changedTouches[0].clientY - start.clientY;
  if (Math.abs(dx) > 48 && Math.abs(dx) > Math.abs(dy) * 2) selectTab(current - Math.sign(dx));
  start = null;
}, {passive: true});
viewer.addEventListener('click', event => {
  if (!event.target.closest('.expand, .screen')) return;
  zoom.showModal();
  updateZoom();
});
// A native caption track translates the film without shipping a second video.
function prepareFilm() {
  video.poster = video.dataset.poster;
  video.src = video.dataset.src;
  const cues = [
    [0, 3.3, 'Velor opens the Dolomites guide.', 'Velor otvara vodič kroz Dolomite.'],
    [3.3, 5.03, 'Find a phrase.', 'Pronađi izraz.'],
    [5.03, 7.53, 'Highlight a line.', 'Istakni redak.'],
    [7.53, 9.53, 'Split the guide.', 'Podijeli vodič.'],
    [9.53, 14.83, 'Preview each ink.', 'Pregledaj svaku boju zasebno.']
  ];
  for (const [lang, label, index] of [['en', 'English', 2], ['hr', 'Hrvatski', 3]]) {
    const track = video.addTextTrack('captions', label, lang);
    for (const cue of cues) track.addCue(new VTTCue(cue[0], cue[1], cue[index]));
    track.mode = lang === 'hr' && document.documentElement.lang === lang ? 'showing' : 'disabled';
  }
}
$('[data-watch]').addEventListener('click', () => {
  if (!video.src) prepareFilm();
  player.showModal();
  video.play().catch(() => {
    if (video.error) $('.fallback').hidden = false;
  });
});
player.addEventListener('close', () => {
  video.pause();
  video.currentTime = 0;
});
for (const dialog of [zoom, player]) {
  $('.close', dialog).addEventListener('click', () => dialog.close());
  dialog.addEventListener('click', event => {
    if (event.target === dialog) dialog.close();
  });
}

const inks = all('.ink');
const plates = all('.sheet img');
const captions = all('.ink-caption p');
inks.forEach((button, index) => {
  button.addEventListener('click', () => {
    inks.forEach((ink, i) => {
      ink.setAttribute('aria-pressed', index === i);
      plates[i].hidden = captions[i].hidden = index !== i;
    });
  });
});

// Load the other plate and window frames only as the visitor approaches each control.
const prepare = new IntersectionObserver(entries => {
  for (const entry of entries) {
    if (!entry.isIntersecting) continue;
    all('img[loading="lazy"]', entry.target).forEach(image => { image.loading = 'eager'; });
    prepare.unobserve(entry.target);
  }
}, {rootMargin: '260px'});
prepare.observe(viewer);
prepare.observe($('.sheet'));

// Preserve native details, including deep links into the old site's sections.
const expanding = new WeakMap();
all('details').forEach(details => {
  const summary = $('summary', details);
  summary.addEventListener('click', event => {
    if (reduced.matches) return;
    event.preventDefault();
    const previous = expanding.get(details);
    const open = previous ? !previous.open : !details.open;
    const from = details.offsetHeight;
    previous?.animation.cancel();
    details.open = true;
    const to = open ? details.offsetHeight : summary.offsetHeight + 1;
    details.style.overflow = 'clip';
    const animation = details.animate([{height: from + 'px'}, {height: to + 'px'}], {
      duration: open ? 370 : 260, easing: 'cubic-bezier(.2,.8,.2,1)'
    });
    expanding.set(details, {animation, open});
    animation.onfinish = () => {
      details.open = open;
      details.style.overflow = '';
      expanding.delete(details);
    };
  });
});
function showAnswer() {
  const target = document.getElementById(location.hash.slice(1));
  if (target?.tagName !== 'DETAILS') return;
  target.open = true;
  target.scrollIntoView({block: 'start'});
}
window.addEventListener('hashchange', showAnswer);
all('a[href^="#"]').forEach(link => link.addEventListener('click', () => {
  if (link.hash === location.hash) showAnswer();
}));

let messageTimer;
const toast = $('.toast');
all('[data-copy]').forEach(button => button.addEventListener('click', async () => {
  button.classList.remove('copied');
  const code = document.getElementById(button.dataset.copy);
  const hr = document.documentElement.lang === 'hr';
  try {
    await navigator.clipboard.writeText(code.textContent.trim());
    button.classList.add('copied');
    setTimeout(() => button.classList.remove('copied'), 1800);
    toast.textContent = hr ? 'Kopirano' : 'Copied to clipboard';
  } catch {
    const selection = getSelection();
    const range = document.createRange();
    range.selectNodeContents(code);
    selection.removeAllRanges();
    selection.addRange(range);
    toast.textContent = hr ? 'Pritisni Ctrl + C za kopiranje' : 'Press Ctrl + C to copy';
  }
  toast.classList.add('show');
  clearTimeout(messageTimer);
  messageTimer = setTimeout(() => toast.classList.remove('show'), 2200);
}));

function runGauge(element) {
  const value = $('strong', element);
  const start = performance.now();
  element.classList.add('running');
  function count(now) {
    const t = Math.min(1, (now - start) / 1550);
    value.textContent = Math.round(85 * (1 - (1 - t) ** 3));
    if (t < 1) requestAnimationFrame(count);
  }
  requestAnimationFrame(count);
}
const reveal = new IntersectionObserver(entries => {
  for (const {target, isIntersecting} of entries) {
    if (!isIntersecting) continue;
    target.classList.remove('waiting');
    if (target.matches('.instrument') && !reduced.matches) runGauge(target);
    reveal.unobserve(target);
  }
}, {rootMargin: '0px 0px -3% 0px'});

let language = navigator.language.toLowerCase().startsWith('hr') ? 'hr' : 'en';
try {
  const saved = localStorage.getItem('velor-lang');
  if (saved === 'en' || saved === 'hr') language = saved;
} catch {}
setLanguage(language);
showAnswer();
updateHeader();
all('.reveal').forEach(element => {
  if (element.getBoundingClientRect().top > innerHeight) element.classList.add('waiting');
  reveal.observe(element);
});
