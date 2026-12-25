// Adds a link to the same page in the other language to the menu bar. The
// English book is published at the site root and the Japanese one under ja/,
// so a page's path relative to its book's root is the same in both.
(function () {
  "use strict";
  var isJa = document.documentElement.lang === "ja";
  var root = new URL(path_to_root || "./", window.location.href);
  var page = window.location.href.slice(root.href.length);
  var other = new URL(isJa ? "../" : "ja/", root);
  var link = document.createElement("a");
  link.href = other.href + page;
  link.textContent = isJa ? "English" : "日本語";
  link.title = isJa ? "Read this page in English" : "このページを日本語で読む";
  link.className = "lang-switch";
  link.style.marginInline = "0.5em";
  var buttons = document.querySelector(".right-buttons");
  if (buttons) {
    buttons.insertBefore(link, buttons.firstChild);
  }
})();
