// 善解輸入法（BopoMola）全站共用主題與外殼控制。
// 每頁於 <head> 同步載入（位於 CSS 之前）：在首次繪製前加入 .has-js 並套用 data-theme，避免閃爍。
(function () {
  "use strict";

  var KEY = "theme";
  var root = document.documentElement;
  root.classList.add("has-js");

  var LABELS = {
    system: "系統",
    light: "暖紙",
    dark: "夜燈"
  };

  function readSaved() {
    try {
      var saved = localStorage.getItem(KEY);
      if (saved === "light" || saved === "dark") return saved;
    } catch (e) {
      /* 私密瀏覽或封鎖儲存時維持當頁運作 */
    }
    return "system";
  }

  function applyRootTheme(choice) {
    if (choice === "light" || choice === "dark") {
      root.setAttribute("data-theme", choice);
    } else {
      root.removeAttribute("data-theme");
    }
  }

  var currentChoice = readSaved();
  applyRootTheme(currentChoice);

  function saveChoice(choice) {
    try {
      if (choice === "light" || choice === "dark") {
        localStorage.setItem(KEY, choice);
      } else {
        localStorage.removeItem(KEY);
      }
    } catch (e) {
      /* 無法寫入儲存空間時仍保留當頁切換 */
    }
  }

  function iconMarkup(choice) {
    if (choice === "light") {
      return (
        '<svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" ' +
        'stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' +
        '<circle cx="12" cy="12" r="4.2"></circle>' +
        '<path d="M12 2.5v2.3M12 19.2v2.3M4.9 4.9l1.6 1.6M17.5 17.5l1.6 1.6M2.5 12h2.3M19.2 12h2.3M4.9 19.1l1.6-1.6M17.5 6.5l1.6-1.6"></path>' +
        "</svg>"
      );
    }
    if (choice === "dark") {
      return (
        '<svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" ' +
        'stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' +
        '<path d="M20.2 14.8A8.5 8.5 0 0 1 9.2 3.8a8.5 8.5 0 1 0 11 11z"></path>' +
        "</svg>"
      );
    }
    return (
      '<svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" ' +
      'stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' +
      '<circle cx="12" cy="12" r="8.5"></circle>' +
      '<path d="M12 3.5a8.5 8.5 0 0 0 0 17V3.5z" fill="currentColor" stroke="none"></path>' +
      "</svg>"
    );
  }

  function checkMarkup() {
    return (
      '<svg class="theme-check" viewBox="0 0 16 16" width="14" height="14" fill="none" ' +
      'stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' +
      '<path d="M3.2 8.4l3 3.1 6.6-6.8"></path>' +
      "</svg>"
    );
  }

  document.addEventListener("DOMContentLoaded", function () {
    var slot = document.querySelector("[data-theme-slot]");
    var triggerBtn = null;
    var popover = null;
    var optionButtons = [];

    function syncThemeUI(active) {
      currentChoice = active;
      if (triggerBtn) {
        triggerBtn.innerHTML = iconMarkup(active);
        triggerBtn.setAttribute("aria-label", "外觀：" + (LABELS[active] || LABELS.system));
        triggerBtn.setAttribute("title", "外觀：" + (LABELS[active] || LABELS.system));
      }
      for (var i = 0; i < optionButtons.length; i++) {
        var btn = optionButtons[i];
        var isCurrent = btn.getAttribute("data-theme-choice") === active;
        btn.setAttribute("aria-pressed", isCurrent ? "true" : "false");
        btn.classList.toggle("is-active", isCurrent);
      }
    }

    function closeThemePopover(restoreFocus) {
      if (!popover || popover.hidden) return;
      popover.hidden = true;
      if (triggerBtn) {
        triggerBtn.setAttribute("aria-expanded", "false");
        if (restoreFocus) triggerBtn.focus();
      }
    }

    function openThemePopover() {
      if (!popover) return;
      closeMobileNav(false);
      popover.hidden = false;
      if (triggerBtn) triggerBtn.setAttribute("aria-expanded", "true");
    }

    if (slot) {
      slot.textContent = "";
      triggerBtn = document.createElement("button");
      triggerBtn.type = "button";
      triggerBtn.className = "theme-trigger";
      triggerBtn.setAttribute("aria-expanded", "false");
      triggerBtn.setAttribute("aria-controls", "theme-popover");

      popover = document.createElement("div");
      popover.id = "theme-popover";
      popover.className = "theme-popover";
      popover.hidden = true;

      var heading = document.createElement("p");
      heading.className = "theme-popover-title";
      heading.id = "theme-popover-title";
      heading.textContent = "外觀";
      popover.appendChild(heading);

      var group = document.createElement("div");
      group.className = "theme-switch";
      group.setAttribute("role", "group");
      group.setAttribute("aria-labelledby", "theme-popover-title");

      var choices = ["system", "light", "dark"];
      for (var i = 0; i < choices.length; i++) {
        var val = choices[i];
        var opt = document.createElement("button");
        opt.type = "button";
        opt.className = "theme-opt";
        opt.setAttribute("data-theme-choice", val);
        opt.setAttribute("aria-pressed", val === currentChoice ? "true" : "false");
        opt.innerHTML = checkMarkup() + "<span>" + LABELS[val] + "</span>";
        opt.addEventListener(
          "click",
          (function (choice) {
            return function () {
              applyRootTheme(choice);
              saveChoice(choice);
              syncThemeUI(choice);
              closeThemePopover(true);
            };
          })(val)
        );
        group.appendChild(opt);
        optionButtons.push(opt);
      }

      popover.appendChild(group);
      slot.appendChild(triggerBtn);
      slot.appendChild(popover);
      syncThemeUI(currentChoice);

      triggerBtn.addEventListener("click", function (e) {
        e.stopPropagation();
        if (popover.hidden) openThemePopover();
        else closeThemePopover(false);
      });

      slot.addEventListener("focusout", function (e) {
        if (!popover || popover.hidden) return;
        // WebKit (iOS / macOS Safari) does not focus tapped buttons and fires focusout with
        // relatedTarget === null before click; only close here on keyboard focus leaving slot.
        // Outside taps/clicks are handled by the document click listener below.
        if (e.relatedTarget && !slot.contains(e.relatedTarget)) {
          closeThemePopover(false);
        }
      });
    }

    // Mobile Navigation Drawer (<= 959px)
    var navToggle = document.querySelector(".nav-toggle");
    var navLinks = document.getElementById("site-links");
    var headerEl = document.querySelector(".site-nav");
    var desktopMq = window.matchMedia ? window.matchMedia("(min-width: 960px)") : null;

    function closeMobileNav(restoreFocus) {
      if (!navToggle || !navLinks) return;
      if (navToggle.getAttribute("aria-expanded") !== "true") return;
      navToggle.setAttribute("aria-expanded", "false");
      navToggle.setAttribute("aria-label", "開啟導覽選單");
      navLinks.classList.remove("is-open");
      if (headerEl) headerEl.classList.remove("nav-open");
      if (restoreFocus) navToggle.focus();
    }

    function toggleMobileNav(focusFirst) {
      if (!navToggle || !navLinks) return;
      var willOpen = navToggle.getAttribute("aria-expanded") !== "true";
      if (willOpen) {
        closeThemePopover(false);
        navToggle.setAttribute("aria-expanded", "true");
        navToggle.setAttribute("aria-label", "關閉導覽選單");
        navLinks.classList.add("is-open");
        if (headerEl) headerEl.classList.add("nav-open");
        if (focusFirst) {
          var firstLink = navLinks.querySelector("a");
          if (firstLink) firstLink.focus();
        }
      } else {
        closeMobileNav(false);
      }
    }

    if (navToggle && navLinks) {
      navToggle.addEventListener("click", function (e) {
        e.stopPropagation();
        toggleMobileNav(e.detail === 0);
      });

      var links = navLinks.querySelectorAll("a");
      for (var j = 0; j < links.length; j++) {
        links[j].addEventListener("click", function () {
          // Defer hiding until after the browser initiates link navigation.
          window.setTimeout(function () {
            closeMobileNav(false);
          }, 0);
        });
      }

      if (headerEl) {
        headerEl.addEventListener("focusout", function (e) {
          if (!navLinks.classList.contains("is-open")) return;
          // On iOS WebKit / macOS Safari, tapping a drawer link fires focusout with
          // relatedTarget === null before click; closing synchronously hides the link and
          // cancels navigation. Outside taps are handled by the document click listener.
          if (e.relatedTarget && !headerEl.contains(e.relatedTarget)) {
            closeMobileNav(false);
          }
        });
      }

      if (desktopMq) {
        var onResize = function (ev) {
          if (ev.matches) closeMobileNav(false);
        };
        if (desktopMq.addEventListener) desktopMq.addEventListener("change", onResize);
        else if (desktopMq.addListener) desktopMq.addListener(onResize);
      }
    }

    document.addEventListener("click", function (e) {
      if (popover && !popover.hidden && slot && !slot.contains(e.target)) {
        closeThemePopover(false);
      }
      if (
        navLinks &&
        navLinks.classList.contains("is-open") &&
        headerEl &&
        !headerEl.contains(e.target)
      ) {
        closeMobileNav(false);
      }
    });

    document.addEventListener("keydown", function (e) {
      if (e.key !== "Escape") return;
      if (popover && !popover.hidden) {
        closeThemePopover(true);
      } else if (navLinks && navLinks.classList.contains("is-open")) {
        closeMobileNav(true);
      }
    });

    window.addEventListener("pageshow", function () {
      closeMobileNav(false);
      closeThemePopover(false);
    });

    // Progressive enhancement: keyboard-focusable wide tables (including dynamically injected tables)
    var enhancedTables = [];
    function updateTableScrollState(wrap) {
      var scrollable = wrap.scrollWidth > wrap.clientWidth + 1;
      wrap.setAttribute("data-scrollable", scrollable ? "true" : "false");
      if (!scrollable) {
        wrap.setAttribute("data-scrolled-start", "true");
        wrap.setAttribute("data-scrolled-end", "true");
        return;
      }
      var sl = wrap.scrollLeft || 0;
      wrap.setAttribute("data-scrolled-start", sl <= 1 ? "true" : "false");
      wrap.setAttribute("data-scrolled-end", sl + wrap.clientWidth >= wrap.scrollWidth - 1 ? "true" : "false");
    }

    function enhanceTables(rootEl) {
      var scope = rootEl || document;
      var tableWraps = scope.querySelectorAll("main .table, #numbers .table");
      for (var tw = 0; tw < tableWraps.length; tw++) {
        var wrap = tableWraps[tw];
        if (!wrap.hasAttribute("tabindex")) wrap.setAttribute("tabindex", "0");
        if (!wrap.hasAttribute("role")) wrap.setAttribute("role", "region");
        if (!wrap.hasAttribute("aria-label")) wrap.setAttribute("aria-label", "資料表格（可水平捲動）");
        if (!wrap.__sjTableBound) {
          wrap.__sjTableBound = true;
          enhancedTables.push(wrap);
          (function (w) {
            w.addEventListener("scroll", function () { updateTableScrollState(w); }, { passive: true });
          })(wrap);
        }
        updateTableScrollState(wrap);
      }
    }

    enhanceTables(document);

    var numbersRoot = document.getElementById("numbers");
    if (numbersRoot && typeof MutationObserver === "function") {
      var tableObserver = new MutationObserver(function () {
        enhanceTables(document);
      });
      tableObserver.observe(numbersRoot, { childList: true, subtree: true });
    }

    window.addEventListener("resize", function () {
      for (var et = 0; et < enhancedTables.length; et++) {
        if (document.body && document.body.contains(enhancedTables[et])) {
          updateTableScrollState(enhancedTables[et]);
        }
      }
    }, { passive: true });

    // Mobile collapsible TOC: collapse after selecting a section link
    var mobileTocs = document.querySelectorAll("details.doc-toc-mobile");
    for (var mt = 0; mt < mobileTocs.length; mt++) {
      (function (det) {
        var tocLinks = det.querySelectorAll('a[href^="#"]');
        for (var tl = 0; tl < tocLinks.length; tl++) {
          tocLinks[tl].addEventListener("click", function () {
            det.open = false;
          });
        }
      })(mobileTocs[mt]);
    }

    // Sticky TOC active section spy (uses getElementById to safely handle CJK/colon IDs; never mutates history)
    var spyContainers = document.querySelectorAll("[data-toc-spy]");
    if (spyContainers.length) {
      var tocEntries = [];
      var targetMap = {};
      var targetList = [];

      for (var sc = 0; sc < spyContainers.length; sc++) {
        var anchors = spyContainers[sc].querySelectorAll('a[href^="#"]');
        for (var ai = 0; ai < anchors.length; ai++) {
          var a = anchors[ai];
          var rawHash = a.getAttribute("href") || "";
          if (rawHash.length < 2) continue;
          var id = rawHash.slice(1);
          try {
            id = decodeURIComponent(id);
          } catch (e) {
            /* keep raw id */
          }
          var el = document.getElementById(id);
          if (!el) continue;
          tocEntries.push({ link: a, id: id, platform: a.getAttribute("data-platform-group") || "" });
          if (!targetMap[id]) {
            targetMap[id] = el;
            targetList.push({ id: id, el: el, platform: a.getAttribute("data-platform-group") || "" });
          }
        }
      }

      var platformNavLinks = document.querySelectorAll(".platform-nav a[data-platform]");

      function setActiveTocId(activeId) {
        if (!activeId) return;
        var activePlatform = "";
        for (var i = 0; i < tocEntries.length; i++) {
          var entry = tocEntries[i];
          var isMatch = entry.id === activeId;
          if (isMatch) {
            entry.link.setAttribute("aria-current", "location");
            if (entry.platform) activePlatform = entry.platform;
          } else {
            entry.link.removeAttribute("aria-current");
          }
        }
        if (platformNavLinks.length && activePlatform) {
          for (var p = 0; p < platformNavLinks.length; p++) {
            var pLink = platformNavLinks[p];
            if (pLink.getAttribute("data-platform") === activePlatform) {
              pLink.setAttribute("aria-current", "location");
            } else {
              pLink.removeAttribute("aria-current");
            }
          }
        }
      }

      if (targetList.length) {
        var readHashId = function () {
          var h = (window.location.hash || "").slice(1);
          try {
            h = decodeURIComponent(h);
          } catch (e) {
            /* keep raw */
          }
          return h;
        };

        var pinnedHash = "";
        var pinnedScrollY = null;
        var pinnedAtBottom = false;
        var isAtBottom = function () {
          var vh = window.innerHeight || 800;
          var docEl = document.documentElement;
          var scrollY = window.scrollY || window.pageYOffset || 0;
          return scrollY + vh >= docEl.scrollHeight - 0.5;
        };
        var pinFromHash = function () {
          var h = readHashId();
          if (h && targetMap[h]) {
            pinnedHash = h;
            pinnedScrollY = null;
            pinnedAtBottom = false;
            setActiveTocId(h);
            window.requestAnimationFrame(function () {
              pinnedScrollY = window.scrollY || window.pageYOffset || 0;
              pinnedAtBottom = isAtBottom();
            });
            return true;
          }
          pinnedHash = "";
          pinnedScrollY = null;
          pinnedAtBottom = false;
          return false;
        };

        var computeActive = function () {
          var navH = 88;
          var vh = window.innerHeight || 800;
          var scrollY = window.scrollY || window.pageYOffset || 0;
          var atBottom = isAtBottom();

          if (pinnedHash && pinnedScrollY !== null) {
            var moved = Math.abs(scrollY - pinnedScrollY);
            if (moved > 24 || (!pinnedAtBottom && atBottom && moved > 0)) {
              pinnedHash = "";
              pinnedScrollY = null;
              pinnedAtBottom = false;
            }
          }

          if (pinnedHash && targetMap[pinnedHash]) {
            var hr = targetMap[pinnedHash].getBoundingClientRect();
            if (atBottom && hr.top >= 0 && hr.top < vh) {
              setActiveTocId(pinnedHash);
              return;
            }
          }

          if (atBottom) {
            var lastEntry = targetList[targetList.length - 1];
            var lr = lastEntry.el.getBoundingClientRect();
            if (lr.top < vh) {
              setActiveTocId(lastEntry.id);
              return;
            }
          }

          var activeId = targetList[0].id;
          for (var k = 0; k < targetList.length; k++) {
            var rect = targetList[k].el.getBoundingClientRect();
            if (rect.top <= navH + 24) {
              activeId = targetList[k].id;
            } else {
              break;
            }
          }
          setActiveTocId(activeId);
        };

        var rafPending = false;
        var onScroll = function () {
          if (rafPending) return;
          rafPending = true;
          window.requestAnimationFrame(function () {
            rafPending = false;
            computeActive();
          });
        };

        window.addEventListener("scroll", onScroll, { passive: true });
        window.addEventListener("resize", onScroll, { passive: true });
        window.addEventListener("hashchange", function () {
          if (!pinFromHash()) computeActive();
        });

        if (!pinFromHash()) computeActive();
      }
    }
  });

  window.__shanjieTheme = {
    get: function () {
      return currentChoice;
    },
    set: function (choice) {
      var valid = choice === "light" || choice === "dark" ? choice : "system";
      currentChoice = valid;
      applyRootTheme(valid);
      saveChoice(valid);
    }
  };
})();
