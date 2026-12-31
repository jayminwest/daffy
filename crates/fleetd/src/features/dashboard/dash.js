// daffy dashboard (fleetd/dashboard.md, "Live updates"). The one script:
// it applies the patches of the page's stream, shows "live", switches the
// theme in place, toggles "Stop following" and makes a table's
// select-all checkbox work. Every page works without it.
(function () {
  "use strict";

  var theme = document.getElementById("theme");
  if (theme) {
    theme.addEventListener("click", function (e) {
      e.preventDefault();
      var next = theme.textContent.trim() === "light" ? "light" : "dark";
      var other = next === "light" ? "dark" : "light";
      document.documentElement.setAttribute("data-theme", next);
      document.cookie = "theme=" + next + "; Path=/; Max-Age=31536000; SameSite=Strict";
      theme.textContent = other;
      theme.href = theme.href.replace(/set=(dark|light)/, "set=" + other);
    });
  }

  // A head's select-all checkbox (data-all: the form its column's
  // checkboxes belong to): hidden until here, it checks or clears them all.
  document.addEventListener("change", function (e) {
    var all = e.target;
    var form = all.getAttribute && all.getAttribute("data-all");
    if (!form) return;
    var boxes = document.querySelectorAll("input[type=checkbox][form]");
    for (var i = 0; i < boxes.length; i++) {
      if (boxes[i].getAttribute("form") === form) boxes[i].checked = all.checked;
    }
  });
  var alls = document.querySelectorAll("input[data-all]");
  for (var a = 0; a < alls.length; a++) alls[a].hidden = false;

  // Feedback modal (daffy-6995c2): open/close, backdrop dismiss, async POST.
  var fbOpen = document.getElementById("feedback-open");
  var fbDialog = document.getElementById("feedback-modal");
  if (fbOpen && fbDialog) {
    var fbForm = document.getElementById("feedback-form");
    var fbPage = document.getElementById("feedback-page");
    var fbMsg = document.getElementById("feedback-message");
    var fbStatus = document.getElementById("feedback-status");
    var fbSend = document.getElementById("feedback-submit");
    var fbCat = document.getElementById("feedback-category");
    var fbClosers = fbDialog.querySelectorAll("[data-fb-close]");
    var setStatus = function (text, cls) {
      if (!fbStatus) return;
      fbStatus.textContent = text;
      fbStatus.className = cls ? "fb-status " + cls : "fb-status";
    };
    fbOpen.addEventListener("click", function () {
      if (fbPage) fbPage.value = location.pathname;
      setStatus("", "");
      if (fbDialog.showModal) fbDialog.showModal();
      else fbDialog.setAttribute("open", "");
      if (fbMsg) fbMsg.focus();
    });
    for (var fi = 0; fi < fbClosers.length; fi++) {
      fbClosers[fi].addEventListener("click", function () {
        if (fbDialog.close) fbDialog.close();
        else fbDialog.removeAttribute("open");
      });
    }
    fbDialog.addEventListener("click", function (e) {
      if (e.target === fbDialog && fbDialog.close) fbDialog.close();
    });
    if (fbForm) {
      fbForm.addEventListener("submit", function (e) {
        if (!window.fetch) return;
        e.preventDefault();
        var msg = fbMsg ? fbMsg.value.trim() : "";
        if (!msg) {
          setStatus("Please enter a message.", "err");
          return;
        }
        if (fbSend) fbSend.disabled = true;
        setStatus("Sending…", "");
        fetch("/feedback", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          credentials: "same-origin",
          body: JSON.stringify({
            page: fbPage ? fbPage.value : location.pathname,
            category: fbCat ? fbCat.value : "other",
            message: msg
          })
        }).then(function (r) {
          return r.json().catch(function () { return {}; }).then(function (d) {
            return { ok: r.ok, data: d };
          });
        }).then(function (res) {
          if (fbSend) fbSend.disabled = false;
          if (!res.ok) {
            setStatus((res.data && res.data.error) || "Failed to send feedback.", "err");
            return;
          }
          setStatus("Feedback sent — thank you.", "ok");
          if (fbMsg) fbMsg.value = "";
          setTimeout(function () {
            if (fbDialog.open && fbDialog.close) fbDialog.close();
          }, 850);
        }).catch(function () {
          if (fbSend) fbSend.disabled = false;
          setStatus("Network error while sending feedback.", "err");
        });
      });
    }
  }

  // Chat (/chat/*): auto-scroll, auto-grow composer, read cursor, Cmd/Ctrl+Enter,
  // submit without reload, and pasted image attachments. Works without script.
  var chatFeed = document.getElementById("messages");
  var scrollBottom = function () {
    if (!chatFeed) return;
    chatFeed.scrollTop = chatFeed.scrollHeight;
  };
  var nearBottom = function () {
    if (!chatFeed) return false;
    return chatFeed.scrollHeight - chatFeed.scrollTop - chatFeed.clientHeight < 140;
  };
  if (chatFeed && !location.hash) scrollBottom();

  var marker = document.getElementById("chat-read");
  if (marker) {
    var read = marker.getAttribute("data-read");
    var through = marker.getAttribute("data-through");
    if (read && through && window.fetch) {
      fetch(read, {
        method: "POST",
        headers: { "Content-Type": "application/x-www-form-urlencoded" },
        body: "through=" + encodeURIComponent(through) +
          "&back=" + encodeURIComponent(location.pathname),
        credentials: "same-origin"
      }).then(function (r) {
        if (!r.ok) return;
        var form = document.getElementById("mark-read");
        if (form) {
          var prev = form.previousElementSibling;
          if (prev && prev.tagName === "P" && /^Unread:/.test(prev.textContent)) prev.remove();
          form.remove();
        }
        marker.remove();
      }).catch(function () {});
    }
  }

  function newId() {
    var bytes = new Uint8Array(16);
    if (window.crypto && crypto.getRandomValues) crypto.getRandomValues(bytes);
    var hex = "";
    for (var i = 0; i < bytes.length; i++) hex += (bytes[i] + 256).toString(16).slice(1);
    return hex;
  }

  function attach(form, blob, file) {
    fetch(blob, {
      method: "POST",
      headers: {
        "Content-Type": file.type || "application/octet-stream",
        "X-Daffy-Filename": encodeURIComponent(file.name || "pasted.png")
      },
      body: file,
      credentials: "same-origin"
    }).then(function (r) {
      if (!r.ok) throw new Error("refused");
      return r.json();
    }).then(function (a) {
      if (!a || !a.hash) return;
      var input = document.createElement("input");
      input.type = "hidden";
      input.name = "blob";
      input.value = a.hash;
      form.appendChild(input);
      var box = document.getElementById("composer-files");
      if (box) {
        var span = document.createElement("span");
        span.className = "small gray";
        span.textContent = a.name || file.name || "pasted.png";
        box.appendChild(span);
      }
    }).catch(function () {});
  }

  var composers = document.querySelectorAll("[data-chat-composer]");
  for (var ci = 0; ci < composers.length; ci++) {
    (function (form) {
      var area = form.querySelector("textarea[name=text]");
      var blob = form.getAttribute("data-blob");
      if (area) {
        var wrap = area.parentElement;
        var ph = wrap && wrap.getAttribute("data-placeholder");
        if (ph && !area.placeholder) area.placeholder = ph;
        var fit = function () {
          area.style.height = "auto";
          area.style.height = Math.min(Math.max(area.scrollHeight, 44), 220) + "px";
        };
        area.addEventListener("input", fit);
        fit();
        area.addEventListener("keydown", function (e) {
          if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
            e.preventDefault();
            if (form.requestSubmit) form.requestSubmit();
            else form.submit();
          }
        });
        area.addEventListener("paste", function (e) {
          var items = (e.clipboardData && e.clipboardData.items) || [];
          for (var i = 0; i < items.length; i++) {
            if (items[i].kind !== "file" || !/^image\//.test(items[i].type)) continue;
            var file = items[i].getAsFile();
            if (!file || !blob) continue;
            e.preventDefault();
            attach(form, blob, file);
          }
        });
      }
      form.addEventListener("submit", function (e) {
        if (!window.fetch || !window.FormData) return;
        e.preventDefault();
        fetch(form.action, {
          method: "POST",
          body: new FormData(form),
          credentials: "same-origin"
        }).then(function (r) {
          if (!r.ok) throw new Error("refused");
          if (area) {
            area.value = "";
            area.style.height = "44px";
          }
          var hashes = form.querySelectorAll("input[name=blob]");
          for (var i = 0; i < hashes.length; i++) hashes[i].remove();
          var box = document.getElementById("composer-files");
          if (box) box.textContent = "";
          var picker = form.querySelector("input[type=file]");
          if (picker) picker.value = "";
          var id = form.querySelector("input[name=msg_id]");
          if (id) id.value = newId();
        }).catch(function () {
          form.submit();
        });
      });
    })(composers[ci]);
  }

  var live = document.getElementById("live");
  if (!live || !window.EventSource) return;
  var ping = Number(live.getAttribute("data-ping-ms")) || 15000;
  var query = new URLSearchParams(location.search);

  // The chat feed: resume the stream after the newest message the page has.
  var feed = document.getElementById("messages");
  if (feed && feed.getAttribute("data-after") && !query.has("after")) {
    query.set("after", feed.getAttribute("data-after"));
  }

  // The list whose new items go on top, and its newest item's seq.
  var list = document.querySelector("[data-follow]");
  var listId = list ? list.id : null;
  var following = !!list && !query.has("before");
  if (list) {
    var first = list.querySelector("[id]");
    var seq = first && /-(\d+)$/.exec(first.id);
    query.set("after", seq ? seq[1] : "0");
  }
  if (list && following) {
    var button = document.createElement("button");
    button.type = "button";
    button.id = "follow";
    button.textContent = "Stop following";
    button.addEventListener("click", function () {
      if (!following) {
        location.reload();
        return;
      }
      following = false;
      button.textContent = "Follow";
    });
    // In the place the page marks (the agent log's filter bar), else in
    // a bar of its own above the list's log block, not inside it.
    var slot = document.querySelector("[data-follow-button]");
    var box = list.closest(".log") || list;
    if (slot) slot.appendChild(button);
    else {
      var bar = document.createElement("div");
      bar.className = "bar";
      bar.appendChild(button);
      box.parentNode.insertBefore(bar, box);
    }
  }

  var timer = null;
  // Disconnected, nothing follows: the button waits for the stream.
  function show(state) {
    live.textContent = state === "on" ? "live" : "live: " + state;
    live.className = state === "on" ? "grn" : "red";
    if (button) button.disabled = state !== "on";
  }
  function alive() {
    show("on");
    clearTimeout(timer);
    timer = setTimeout(function () { show("disconnected"); }, 2 * ping);
  }

  function apply(p) {
    var el = document.getElementById(p.id);
    if (!el || (p.id === listId && !following)) return;
    if (p.op === "replace") {
      el.outerHTML = p.html;
    } else if (p.op === "prepend") {
      var into = el.tBodies && el.tBodies.length ? el.tBodies[0] : el;
      into.insertAdjacentHTML("afterbegin", p.html);
    } else if (p.op === "append") {
      var stick = el === chatFeed && nearBottom();
      el.insertAdjacentHTML("beforeend", p.html);
      if (stick) scrollBottom();
    } else if (p.op === "remove") {
      el.remove();
    }
  }

  var path = location.pathname.replace(/\/+$/, "") + "/stream";
  var search = query.toString();
  var source = new EventSource(path + (search ? "?" + search : ""));
  source.onopen = alive;
  source.onerror = function () {
    clearTimeout(timer);
    show("disconnected");
  };
  source.addEventListener("ping", alive);
  source.addEventListener("patch", function (e) {
    alive();
    try {
      apply(JSON.parse(e.data));
    } catch (_) {
      // A patch the page cannot apply: a reload shows the state.
    }
  });
})();
