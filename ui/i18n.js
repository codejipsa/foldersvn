// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
// 2026-12-08: UI language. Korean text is the key; if missing from the English dictionary (ui/lang/en*.js), the Korean text is used as is.
// 2026-12-08: Plain script loaded before main.js. The language is kept in localStorage and synced with the app settings at startup.
(function () {
  const STORAGE_KEY = "foldersvn.lang";
  const stored = localStorage.getItem(STORAGE_KEY);
  const lang =
    stored === "ko" || stored === "en"
      ? stored
      : String(navigator.language || "").toLowerCase().startsWith("ko")
        ? "ko"
        : "en";
  const dict = lang === "en" ? window.I18N_EN || {} : {};
  const has = (key) => Object.prototype.hasOwnProperty.call(dict, key);
  const HANGUL = /[가-힣]/;
  const ATTRS = ["title", "placeholder", "aria-label", "alt", "data-empty"];
  const SKIP = "SCRIPT,STYLE,[data-i18n-skip]";

  function fill(text, params) {
    if (!params) return text;
    return text.replace(/\{(\w+)\}/g, (m, k) => (k in params ? String(params[k]) : m));
  }

  // 2026-12-08: Keys may contain placeholders such as `{n}`, filled from the second argument: t(key, { n }).
  function t(ko, params) {
    return fill(lang === "en" && has(ko) ? dict[ko] : ko, params);
  }

  function translateText(node) {
    const raw = node.nodeValue;
    if (!raw || !HANGUL.test(raw)) return;
    const key = raw.trim();
    if (has(key)) node.nodeValue = raw.replace(key, dict[key]);
  }

  function translateAttrs(el) {
    for (const name of ATTRS) {
      const value = el.getAttribute(name);
      if (value && HANGUL.test(value) && has(value.trim())) el.setAttribute(name, dict[value.trim()]);
    }
  }

  function skipped(node) {
    const el = node.nodeType === 1 ? node : node.parentElement;
    return !el || !!el.closest(SKIP);
  }

  // 2026-12-08: Replaces fixed text in static HTML and text inserted by main.js with the dictionary. User data areas use data-i18n-skip.
  function apply(root) {
    if (lang !== "en" || !root) return;
    if (root.nodeType === 3) {
      if (!skipped(root)) translateText(root);
      return;
    }
    if (root.nodeType !== 1 || skipped(root)) return;
    translateAttrs(root);
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, {
      acceptNode: (n) => (n.nodeType === 1 && n.matches(SKIP) ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT),
    });
    for (let n = walker.nextNode(); n; n = walker.nextNode()) {
      if (n.nodeType === 3) translateText(n);
      else translateAttrs(n);
    }
  }

  function observe() {
    new MutationObserver((records) => {
      for (const r of records) {
        if (r.type === "childList") r.addedNodes.forEach(apply);
        else if (r.type === "characterData") apply(r.target);
        else if (r.type === "attributes" && !skipped(r.target)) translateAttrs(r.target);
      }
    }).observe(document.documentElement, {
      subtree: true,
      childList: true,
      characterData: true,
      attributes: true,
      attributeFilter: ATTRS,
    });
  }

  function setLang(code) {
    localStorage.setItem(STORAGE_KEY, code);
  }

  window.I18N = { lang, t, apply, setLang, has };
  window.t = t;
  document.documentElement.lang = lang;
  if (lang === "en") {
    const start = () => {
      apply(document.body);
      observe();
    };
    if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", start);
    else start();
  }
})();
