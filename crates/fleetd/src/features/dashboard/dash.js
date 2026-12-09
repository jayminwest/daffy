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

  var live = document.getElementById("live");
  if (!live || !window.EventSource) return;
  var ping = Number(live.getAttribute("data-ping-ms")) || 15000;
  var query = new URLSearchParams(location.search);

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
