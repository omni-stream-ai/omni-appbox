    const clientId = crypto.randomUUID ? crypto.randomUUID() : Math.random().toString(36).slice(2);
    (function () {
      "use strict";

      var state = {
        token: "",
        role: "",
        sessions: [],
        artifacts: [],
        selectedId: "",
        frameEpoch: 0,
        frameTimer: 0,
        eventsTimer: 0,
        sessionsTimer: 0,
        artifactsTimer: 0,
        frameAbort: null,
        frameUrl: "",
        frameTag: "",
        inputConnection: null,
        pointerStart: null,
        touchQueue: Promise.resolve(),
        busy: false
      };

      var roleNames = { owner: "所有者", operator: "项目管理员", viewer: "只读访客", controller: "控制者" };
      var actionNames = {
        start: "创建会话", takeover: "开启交互桌面", claim: "申请控制权",
        release: "释放控制权", stop: "停止会话", record: "开始录制",
        finish: "结束录制", click: "点击", type: "输入", key: "按键",
        scroll: "滚动", drag: "拖动", snapshot: "截图", share: "分享"
      };
      var $ = function (selector) { return document.querySelector(selector); };
      var appShell = $("#appShell");
      var sessionList = $("#sessionList");
      var screenViewport = $("#screenViewport");
      var frameImage = $("#frameImage");
      var screenEmpty = $("#screenEmpty");
      var frameStatus = $("#frameStatus");
      var frameStatusText = $("#frameStatusText");
      var exchangeProjectInput = $("#exchangeProject");

      function escapeHtml(value) {
        return String(value == null ? "" : value).replace(/[&<>"']/g, function (ch) {
          return ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", "\"": "&quot;", "'": "&#39;" })[ch];
        });
      }

      function errorText(error) {
        return error && error.message ? error.message : String(error || "请求失败");
      }

      function toast(message, kind) {
        var item = document.createElement("div");
        item.className = "toast" + (kind === "error" ? " error" : "");
        item.innerHTML = '<span class="toast-mark"></span><span>' + escapeHtml(message) + '</span>';
        $("#toastRegion").appendChild(item);
        window.setTimeout(function () {
          item.style.opacity = "0";
          item.style.transform = "translateY(-4px)";
          item.style.transition = "opacity .18s ease, transform .18s ease";
          window.setTimeout(function () { item.remove(); }, 200);
        }, 4200);
      }

      function selectedSession() {
        return state.sessions.find(function (session) { return String(session.id) === String(state.selectedId); }) || null;
      }

      function canManage() {
        return state.role === "owner";
      }

      function canRequestControl() {
        return state.role === "owner" || state.role === "operator" || state.role === "controller";
      }

      function supportsControl(session) {
        return !!session && (session.mode === "desktop" || session.mode === "realtime") && session.control_available !== false;
      }

      function holdsControl() {
        var session = selectedSession();
        return supportsControl(session) && !!session.control && canRequestControl();
      }

      function canInteract() {
        return holdsControl() && state.inputConnection !== null && !state.busy &&
          !document.hidden && navigator.onLine;
      }

      function apiUrl(path) {
        return "/api/" + path.replace(/^\/+/, "");
      }

      async function requestJson(path, options) {
        var token = state.token;
        var method = (options && options.method) || "GET";
        var headers = { "X-AppBox-Client": clientId, "Authorization": "Bearer " + token, "Accept": "application/json" };
        var fetchOptions = { method: method, headers: headers, cache: "no-store" };
        if (options && options.signal) fetchOptions.signal = options.signal;
        if (options && options.body !== undefined) {
          headers["Content-Type"] = "application/json";
          fetchOptions.body = JSON.stringify(options.body);
        }
        var response = await fetch(apiUrl(path), fetchOptions);
        var data = null;
        try { data = await response.json(); } catch (_) {}
        if (!response.ok) throw new Error(data && data.error ? data.error : "请求失败（HTTP " + response.status + "）");
        return data;
      }

      async function requestBinary(path) {
        var response = await fetch(apiUrl(path), {
          method: "GET",
          headers: { "X-AppBox-Client": clientId, "Authorization": "Bearer " + state.token },
          cache: "no-store"
        });
        if (!response.ok) {
          var data = null;
          try { data = await response.json(); } catch (_) {}
          throw new Error(data && data.error ? data.error : "下载失败（HTTP " + response.status + "）");
        }
        return response.blob();
      }

      async function getMe(token) {
        state.token = token;
        var result = await requestJson("me");
        if (!result || !["owner", "viewer", "controller","operator"].includes(result.role)) {
          throw new Error("服务返回了无效的访问角色");
        }
        state.role = result.role;
        return result;
      }

      function showGate(message) {
        $("#loginGate").hidden = false;
        appShell.setAttribute("aria-hidden", "true");
        $("#loginError").textContent = message || "";
        $("#loginForm").elements.token.focus();
      }

      function closeGate() {
        $("#loginGate").hidden = true;
        appShell.removeAttribute("aria-hidden");
      }

      function logout() {
        sessionStorage.removeItem("appbox_token");
        state.token = "";
        state.role = "";
        $("#sharedEvidence").hidden = true;
        $("#sharedEvidenceSession").textContent = "";
        $("#sharedEvidenceArtifacts").replaceChildren();
        $("#evidenceHistory").close();
        $("#evidenceRuns").replaceChildren();
        $("#evidenceDetail").replaceChildren();
        $("#artifactList").textContent = "";
        $("#eventList").textContent = "";
        state.sessions = [];
        state.artifacts = [];
        state.selectedId = "";
        stopFramePolling();
        window.clearInterval(state.sessionsTimer);
        window.clearInterval(state.artifactsTimer);
        window.clearInterval(state.eventsTimer);
        renderSessionList();
        renderSelection();
        showGate("");
      }

      function setFrameStatus(message, isError) {
        frameStatusText.textContent = message;
        frameStatus.classList.toggle("error", !!isError);
      }

      function setInputConnection(ready) {
        if (ready === (state.inputConnection !== null)) return;
        if (ready) {
          state.inputConnection = new AbortController();
        } else {
          state.inputConnection.abort();
          state.inputConnection = null;
          state.pointerStart = null;
        }
        updateInputAvailability();
      }

      function revokeFrameUrl() {
        if (state.frameUrl) {
          URL.revokeObjectURL(state.frameUrl);
          state.frameUrl = "";
        }
      }

      function stopFramePolling() {
        setInputConnection(false);
        state.frameEpoch += 1;
        window.clearTimeout(state.frameTimer);
        if (state.frameAbort) state.frameAbort.abort();
        state.frameAbort = null;
        state.frameTag = "";
        revokeFrameUrl();
        frameImage.removeAttribute("src");
        frameImage.hidden = true;
      }

      async function fetchFrame(sessionId, epoch) {
        var aborter = new AbortController();
        var timeout = window.setTimeout(function () { aborter.abort(); }, 5000);
        state.frameAbort = aborter;
        try {
          var headers = { "X-AppBox-Client": clientId, "Authorization": "Bearer " + state.token };
          if (state.frameTag) headers["If-None-Match"] = state.frameTag;
          var response = await fetch(apiUrl(encodeURIComponent(sessionId) + "/frame"), {
            method: "GET",
            headers: headers,
            cache: "no-store",
            signal: aborter.signal
          });
          if (epoch !== state.frameEpoch || String(state.selectedId) !== String(sessionId)) return;
          if (response.status === 304) {
            if (frameImage.complete && frameImage.naturalWidth) {
              frameImage.hidden = false;
              screenEmpty.hidden = true;
              setFrameStatus("实时画面", false);
              setInputConnection(true);
            }
            return;
          }
          if (!response.ok) {
            var data = null;
            try { data = await response.json(); } catch (_) {}
            throw new Error(data && data.error ? data.error : "无法获取画面（HTTP " + response.status + "）");
          }
          var blob = await response.blob();
          if (epoch !== state.frameEpoch || String(state.selectedId) !== String(sessionId)) return;
          var nextUrl = URL.createObjectURL(blob);
          var previousUrl = state.frameUrl;
          state.frameUrl = nextUrl;
          state.frameTag = response.headers.get("ETag") || "";
          frameImage.onload = function () {
            if (state.frameUrl !== nextUrl) return;
            frameImage.hidden = false;
            screenEmpty.hidden = true;
            $("#frameDimensions").textContent = frameImage.naturalWidth + " × " + frameImage.naturalHeight;
            setFrameStatus("实时画面", false);
            setInputConnection(true);
          };
          frameImage.onerror = function () {
            if (state.frameUrl !== nextUrl) return;
            state.frameTag = "";
            revokeFrameUrl();
            setInputConnection(false);
            setFrameStatus("画面格式无法读取", true);
          };
          frameImage.src = nextUrl;
          if (previousUrl) URL.revokeObjectURL(previousUrl);
        } catch (error) {
          if (epoch === state.frameEpoch && String(state.selectedId) === String(sessionId)) {
            state.frameTag = "";
            revokeFrameUrl();
            frameImage.removeAttribute("src");
            setInputConnection(false);
            var message = aborter.signal.aborted ? "画面请求超时" : errorText(error);
            setFrameStatus(message, true);
            $("#screenEmptyTitle").textContent = "暂时无法显示画面";
            $("#screenEmptyCopy").textContent = message;
            screenEmpty.hidden = false;
            frameImage.hidden = true;
          }
        } finally {
          window.clearTimeout(timeout);
          if (state.frameAbort === aborter) state.frameAbort = null;
        }
      }

      function startFramePolling() {
        stopFramePolling();
        var session = selectedSession();
        if (!session) {
          screenEmpty.hidden = false;
          $("#screenEmptyTitle").textContent = "等待选择会话";
          $("#screenEmptyCopy").textContent = "选择一个会话，即可在这里查看远程会话画面。";
          setFrameStatus("等待画面", false);
          $("#frameDimensions").textContent = "画面未连接";
          return;
        }
        var epoch = state.frameEpoch;
        screenEmpty.hidden = false;
        $("#screenEmptyTitle").textContent = "正在连接画面";
        $("#screenEmptyCopy").textContent = "正在读取所选会话的远程画面…";
        setFrameStatus("正在连接", false);
        var tick = async function () {
          if (epoch !== state.frameEpoch || String(state.selectedId) !== String(session.id)) return;
          if (!document.hidden && navigator.onLine) await fetchFrame(session.id, epoch);
          if (epoch === state.frameEpoch && String(state.selectedId) === String(session.id)) {
            state.frameTimer = window.setTimeout(tick, holdsControl() ? 80 : 600);
          }
        };
        tick();
      }

      window.addEventListener("offline", function () {
        stopFramePolling();
        screenEmpty.hidden = false;
        $("#screenEmptyTitle").textContent = "网络已断开";
        $("#screenEmptyCopy").textContent = "连接恢复后会重新读取画面。";
        setFrameStatus("网络已断开，等待恢复", true);
      });
      async function reconnect() {
        var epoch = state.frameEpoch;
        var session = selectedSession();
        if (session) {
          session.control = false;
          renderSelection();
        }
        setFrameStatus("正在恢复连接", false);
        await refreshSessions();
        if (epoch === state.frameEpoch && !document.hidden && navigator.onLine) {
          startFramePolling();
          refreshEvents();
        }
      }
      window.addEventListener("online", reconnect);
      document.addEventListener("visibilitychange", function () {
        if (document.hidden) stopFramePolling();
        else if (selectedSession() && navigator.onLine) reconnect();
      });

      function renderSessionList() {
        $("#sessionCount").textContent = String(state.sessions.length);
        $("#statSessions").textContent = String(state.sessions.length);
        $("#statDesktops").textContent = String(state.sessions.filter(function (session) { return session.mode === "desktop" || session.mode === "realtime"; }).length);
        $("#statRecording").textContent = String(state.sessions.filter(function (session) { return !!session.recording; }).length);
        if (!state.sessions.length) {
          sessionList.innerHTML = '<div class="feed-empty" style="padding:8px 10px">暂无运行中的会话</div>';
          return;
        }
        sessionList.innerHTML = state.sessions.map(function (session) {
          var id = escapeHtml(session.id);
          var project = escapeHtml(session.project || "未命名项目");
          var runtime = escapeHtml(sessionRuntimeLabel(session));
          var isDesktop = session.mode === "desktop" || session.mode === "realtime";
          var label = (session.mode === "realtime" ? "实时模式" : (isDesktop ? "交互桌面" : "无头会话")) + (session.application ? " · 项目运行中" : "");
          return '<button type="button" class="session-item' + (String(session.id) === String(state.selectedId) ? " selected" : "") + '" data-select="' + id + '">' +
            '<span class="session-dot' + (isDesktop ? " desktop" : "") + '"></span>' +
            '<span><span class="session-name">' + project + '</span><span class="session-detail">' + label + " · " + runtime + '</span></span></button>';
        }).join("");
      }

      function sessionRuntimeLabel(session) {
        if (session.runtime === "android") return "Android";
        if (session.runtime === "native") return "原生 Linux 应用";
        return session.profile || "临时 Profile";
      }

      function renderSelection() {
        var session = selectedSession();
        var actions = $("#sessionActions");
        var badges = $("#selectedBadges");
        if (!session) {
          $("#selectedTitle").textContent = "选择一个会话";
          $("#selectedMeta").textContent = state.sessions.length ? "从左侧会话列表打开远程画面" : "创建会话后，可在这里查看运行状态";
          badges.innerHTML = '<span class="badge">尚未选择</span>';
          actions.innerHTML = '<button class="btn compact" type="button" data-action="refresh">刷新</button>';
          screenViewport.classList.remove("interactive");
          updateInputAvailability();
          return;
        }

        $("#selectedTitle").textContent = session.project || String(session.id);
        if (session.project && !exchangeProjectInput.value) exchangeProjectInput.value = session.project;
        var runtimeLabel = sessionRuntimeLabel(session);
        $("#selectedMeta").textContent = "会话 " + String(session.id) + " · " + runtimeLabel;
        var modeBadge = session.mode === "realtime"
          ? '<span class="badge green"><span class="mini-dot"></span>实时模式</span>'
          : (session.mode === "desktop" ? '<span class="badge green">交互桌面</span>' : '<span class="badge">无头会话</span>');
        var controlBadge = supportsControl(session)
          ? (session.occupied ? '<span class="badge orange"><span class="mini-dot"></span>控制权已占用</span>' : '<span class="badge green">可申请控制权</span>')
          : "";
        var recordingBadge = session.recording ? '<span class="badge red"><span class="mini-dot"></span>录制中</span>' : "";
        if (session.recording_error) recordingBadge = '<span class="badge red">录制失败</span>';
        var applicationBadge = session.application ? '<span class="badge green">项目运行中</span>' : "";
        var warnings = Array.isArray(session.warnings) ? session.warnings.filter(Boolean) : [];
        var warningBadge = warnings.length
          ? '<span class="badge orange" title="' + escapeHtml(warnings.join(" ")) + '">兼容提示</span>'
          : "";
        badges.innerHTML = modeBadge + applicationBadge + controlBadge + recordingBadge + warningBadge + (session.display ? '<span class="badge">显示器 ' + escapeHtml(session.display) + '</span>' : "");

        var buttons = '<button class="btn compact" type="button" data-action="refresh">刷新</button>';
        if (canManage() || state.role === "operator") {
          if (!supportsControl(session) && (session.runtime === "native" || session.runtime === "android" || session.mode === "headless")) buttons += '<button class="btn soft" type="button" data-action="takeover">开启独立交互桌面</button>';
          if (supportsControl(session)) buttons += session.control
            ? '<button class="btn soft" type="button" data-action="release">释放控制权</button>'
            : '<button class="btn primary" type="button" data-action="claim">申请控制权</button>';
          buttons += session.recording
            ? '<button class="btn compact" type="button" data-action="finish">结束录制</button>'
            : '<button class="btn compact" type="button" data-action="record">录制</button>';
          buttons += '<button class="btn compact" type="button" data-action="snapshot">截图</button>';
          if (canManage()) buttons += '<button class="btn compact" type="button" data-action="share">分享</button>';
          buttons += '<button class="btn danger compact" type="button" data-action="stop">停止</button>';
        } else if (state.role === "controller" && supportsControl(session)) {
          buttons += session.control
            ? '<button class="btn soft" type="button" data-action="release">释放控制权</button>'
            : '<button class="btn primary" type="button" data-action="claim">申请控制权</button>';
        }
        actions.innerHTML = buttons;
        updateInputAvailability();
      }

      function updateInputAvailability() {
        var enabled = canInteract();
        screenViewport.classList.toggle("interactive", enabled);
        $("#typeInput").disabled = !enabled;
        $("#typeSubmit").disabled = !enabled;
        document.querySelectorAll(".key-btn").forEach(function (button) { button.disabled = !enabled; });
        if (enabled) {
          $("#interactionHint").textContent = "点击或触摸画面即可操作，也可使用键盘输入。";
          $("#controlFootnote").textContent = "已获得控制权。";
        } else if (holdsControl()) {
          $("#interactionHint").textContent = "等待实时画面恢复后即可继续操作。";
          $("#controlFootnote").textContent = "画面暂不可操作。";
        } else if (selectedSession() && !supportsControl(selectedSession())) {
          $("#interactionHint").textContent = "当前为无头会话，可按需开启独立交互桌面。";
          $("#controlFootnote").textContent = "开启交互桌面后即可输入。";
        } else if (state.role === "viewer") {
          $("#interactionHint").textContent = "当前令牌为只读访问，可观看画面。";
          $("#controlFootnote").textContent = "此令牌仅可查看画面。";
        } else if (selectedSession() && !supportsControl(selectedSession())) {
          $("#interactionHint").textContent = "当前会话仅支持查看画面。";
          $("#controlFootnote").textContent = "可开启独立交互桌面进行操作。";
        } else {
          $("#interactionHint").textContent = "选择交互桌面并申请控制权后，可点击画面或使用键盘。";
          $("#controlFootnote").textContent = "申请控制权后即可输入。";
        }
      }

      function formatTime(value) {
        if (!value) return "—";
        var date = new Date(typeof value === "number" ? value * 1000 : value);
        if (Number.isNaN(date.getTime())) return String(value);
        return new Intl.DateTimeFormat("zh-CN", { hour: "2-digit", minute: "2-digit", second: "2-digit" }).format(date);
      }

      async function refreshEvents() {
        var session = selectedSession();
        if (!session) {
          $("#eventList").innerHTML = '<div class="feed-empty">选择会话后显示事件。</div>';
          return;
        }
        try {
          var rows = await requestJson(encodeURIComponent(session.id) + "/events");
          if (String(state.selectedId) !== String(session.id)) return;
          if (!Array.isArray(rows) || rows.length === 0) {
            $("#eventList").innerHTML = '<div class="feed-empty">暂无事件。</div>';
            return;
          }
          $("#eventList").innerHTML = rows.slice(-6).reverse().map(function (event) {
            return '<div class="feed-item"><span class="feed-mark"></span><span class="feed-text">' + escapeHtml(event.action || "事件") + '</span><span class="feed-time">' + escapeHtml(formatTime(event.time)) + '</span></div>';
          }).join("");
        } catch (error) {
          $("#eventList").innerHTML = '<div class="feed-empty">' + escapeHtml(errorText(error)) + '</div>';
        }
      }

      function formatSize(bytes) {
        var size = Number(bytes);
        if (!Number.isFinite(size) || size < 0) return "大小未知";
        if (size < 1024) return size + " B";
        if (size < 1024 * 1024) return (size / 1024).toFixed(1) + " KB";
        return (size / (1024 * 1024)).toFixed(1) + " MB";
      }

      function renderArtifacts() {
        $("#statArtifacts").textContent = String(state.artifacts.length);
        if (!state.artifacts.length) {
          $("#artifactList").innerHTML = '<div class="feed-empty">暂无可下载产物。</div>';
          return;
        }
        $("#artifactList").innerHTML = state.artifacts.map(function (artifact) {
          return '<div class="artifact-item"><div class="file-icon"><svg viewBox="0 0 24 24" fill="none"><path d="M6.5 3.8h7l4 4v12.4H6.5a2 2 0 0 1-2-2V5.8a2 2 0 0 1 2-2Z" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round"/><path d="M13.5 4v4h4M8 13h7" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/></svg></div><div class="artifact-info"><div class="artifact-name" title="' + escapeHtml(artifact.name) + '">' + escapeHtml(artifact.name) + '</div><div class="artifact-size">' + escapeHtml(formatSize(artifact.size)) + '</div></div><button class="quiet-icon artifact-download" type="button" data-download="' + escapeHtml(artifact.name) + '" title="下载 ' + escapeHtml(artifact.name) + '" aria-label="下载 ' + escapeHtml(artifact.name) + '"><svg viewBox="0 0 24 24" fill="none"><path d="M12 4v11m0 0 4-4m-4 4-4-4M5 18v2h14v-2" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/></svg></button></div>';
        }).join("");
      }

      async function refreshArtifacts() {
        try {
          var rows = await requestJson("artifacts");
          state.artifacts = Array.isArray(rows) ? rows : [];
          renderArtifacts();
        } catch (error) {
          $("#artifactList").innerHTML = '<div class="feed-empty">' + escapeHtml(errorText(error)) + '</div>';
        }
      }

      function exchangeProject() {
        var project = exchangeProjectInput.value.trim();
        if (!/^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$/u.test(project)) {
          toast("请输入有效的项目名称", "error");
          return "";
        }
        localStorage.setItem("appbox.exchangeProject", project);
        return project;
      }

      function exchangePath(project, name) {
        return "projects/" + encodeURIComponent(project) + "/exchange" +
          (name ? "/" + encodeURIComponent(name) : "");
      }

      function renderExchange(files) {
        $("#exchangeClear").hidden = !(canManage() && files.length);
        if (!files.length) {
          $("#exchangeList").innerHTML = '<div class="feed-empty">该项目还没有交换文件。</div>';
          return;
        }
        var icon = '<div class="file-icon"><svg viewBox="0 0 24 24" fill="none"><path d="M6.5 3.8h7l4 4v12.4H6.5a2 2 0 0 1-2-2V5.8a2 2 0 0 1 2-2Z" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round"/><path d="M13.5 4v4h4M8 13h7" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/></svg></div>';
        $("#exchangeList").innerHTML = files.map(function (file) {
          var name = escapeHtml(file.name);
          var download = '<button class="quiet-icon artifact-download" type="button" data-exchange-download="' + name + '" title="下载 ' + name + '" aria-label="下载 ' + name + '"><svg viewBox="0 0 24 24" fill="none"><path d="M12 4v11m0 0 4-4m-4 4-4-4M5 18v2h14v-2" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/></svg></button>';
          var remove = canManage()
            ? '<button class="quiet-icon artifact-download" type="button" data-exchange-remove="' + name + '" title="删除 ' + name + '" aria-label="删除 ' + name + '"><svg viewBox="0 0 24 24" fill="none"><path d="M5 7h14M10 7V4.8h4V7m-7 0 .8 12h8.4L17 7M10 10.5v6M14 10.5v6" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg></button>'
            : "";
          return '<div class="artifact-item">' + icon +
            '<div class="artifact-info"><div class="artifact-name" title="' + name + '">' + name +
            '</div><div class="artifact-size">' + escapeHtml(formatSize(file.size)) + '</div></div>' +
            download + remove + '</div>';
        }).join("");
      }

      async function refreshExchange() {
        var project = exchangeProject();
        if (!project) return;
        var status = $("#exchangeStatus");
        status.textContent = "正在读取 " + project + "…";
        try {
          var result = await requestJson(exchangePath(project));
          var files = Array.isArray(result.files) ? result.files : [];
          renderExchange(files);
          status.textContent = project + " · " + files.length + " 个文件";
        } catch (error) {
          status.textContent = errorText(error);
          $("#exchangeList").innerHTML = '<div class="feed-empty">' + escapeHtml(errorText(error)) + '</div>';
        }
      }

      function downloadExchange(name) {
        var project = exchangeProjectInput.value.trim();
        if (!project) return;
        downloadArtifact(name, exchangePath(project, name));
      }

      async function removeExchange(name) {
        var project = exchangeProjectInput.value.trim();
        if (!project || !window.confirm("删除项目文件 " + name + "？")) return;
        try {
          await requestJson(exchangePath(project, name), { method: "DELETE" });
          toast("已删除 " + name);
          await refreshExchange();
        } catch (error) {
          toast(errorText(error), "error");
        }
      }

      async function refreshSessions() {
        var token = state.token;
        try {
          var rows = await requestJson("sessions");
          if (state.token !== token) return;
          var hadControl = holdsControl();
          refreshCapacity();
          state.sessions = Array.isArray(rows) ? rows : [];
          if (hadControl && !holdsControl()) setInputConnection(false);
          if (!state.sessions.some(function (session) { return String(session.id) === String(state.selectedId); })) {
            state.selectedId = state.sessions.length ? String(state.sessions[0].id) : "";
            renderSelection();
            startFramePolling();
            refreshEvents();
          } else {
            renderSelection();
          }
          renderSessionList();
        } catch (error) {
          toast(errorText(error), "error");
        }
      }

      $("#previewClean").onclick=async function(){
        try {
          const rows=await requestJson("clean");
          const bytes=rows.reduce((sum,item)=>sum+item.bytes,0);
          $("#cleanSummary").textContent=rows.length+" 项可回收，共 "+formatSize(bytes);
          if (rows.length && confirm("按当前策略清理过期数据？执行时会重新核对占用。\n"+rows.slice(0,10).map(item=>item.name+" · "+formatSize(item.bytes)).join("\n"))) {
            await requestJson("clean",{method:"POST",body:{}});
            $("#cleanSummary").textContent="已按保留策略清理";
            await Promise.all([refreshCapacity(),refreshArtifacts()]);
          }
        } catch(err) {toast(errorText(err),"error");}
      };
      async function refreshCapacity() {
        if (!canManage()) return;
        try {
          const [stats, jobs] = await Promise.all([requestJson("storage"),requestJson("queue")]);
          $("#capacity").textContent = "本机使用 " + formatSize(stats.bytes) + " / " + formatSize(stats.limit)
            + " · 证据保护 " + formatSize(stats.protected_recordings || 0);
          const pending = jobs.filter(job=>["queued","starting"].includes(job.status));
          $("#jobs").innerHTML = pending.map(job=>'<div class="feed-item"><span class="feed-text">' + escapeHtml(job.project) + (job.status==="queued" ? " 等待中" : " 启动中") + '</span><button class="btn compact" data-cancel="'+escapeHtml(job.id)+'">取消</button></div>').join("");
        } catch (err) { toast(errorText(err),"error"); }
      }
      $("#jobs").addEventListener("click",async function(event){
        const id=event.target.dataset.cancel;
        if (!id) return;
        try {await requestJson("queue/"+encodeURIComponent(id)+"/cancel",{method:"POST",body:{}}); await refreshCapacity();}
        catch(err){toast(errorText(err),"error");}
      });
      async function loadWorkspace(identity) {
        if (identity.scope === "evidence") {
          appShell.hidden = true;
          $("#sharedEvidence").hidden = false;
          $("#sharedEvidenceSession").textContent = identity.session || "";
          closeGate();
          $("#sharedEvidenceTitle").focus();
          const list = $("#sharedEvidenceArtifacts");
          const pending = document.createElement("p");
          pending.textContent = "正在读取验收证据…";
          list.replaceChildren(pending);
          try {
            const artifacts = await requestJson("artifacts");
            if (pending.isConnected) renderEvidenceArtifacts(list, artifacts, "artifacts");
          } catch (error) {
            pending.textContent = errorText(error);
          }
          return;
        }
        appShell.hidden = false;
        $("#newSessionPanel").hidden = !canManage();
        $("#evidenceHistoryButton").hidden = !canManage();
        $("#artifactPanel").hidden = false;
        refreshCapacity();
        closeGate();
        $("#roleLabel").textContent = roleNames[state.role] || state.role;
        $("#userAvatar").textContent = state.role === "owner" ? "主" : (state.role === "controller" ? "控" : "访");
        renderSessionList();
        renderSelection();
        await Promise.all([refreshSessions(), refreshArtifacts()]);
        refreshEvents();
        startFramePolling();
        window.clearInterval(state.sessionsTimer);
        window.clearInterval(state.artifactsTimer);
        window.clearInterval(state.eventsTimer);
        state.sessionsTimer = window.setInterval(refreshSessions, 10000);
        state.artifactsTimer = window.setInterval(refreshArtifacts, 25000);
        state.eventsTimer = window.setInterval(refreshEvents, 12000);
      }

      async function postAction(action, body, signal) {
        var session = selectedSession();
        if (!session) throw new Error("请先选择会话");
        var response = await requestJson(encodeURIComponent(session.id) + "/" + action, {
          method: "POST",
          body: body || {},
          signal: signal
        });
        return response;
      }

      async function performAction(action) {
        if (state.busy && action !== "refresh") return;
        var session = selectedSession();
        if (action === "evidence-history" && canManage()) {
          const dialog = $("#evidenceHistory");
          const form = $("#evidenceSearch");
          if (session && !form.elements.project.value) form.elements.project.value = session.project;
          dialog.showModal();
          if (form.elements.project.value) form.requestSubmit();
          return;
        }
        if (action === "refresh") {
          await Promise.all([refreshSessions(), refreshArtifacts()]);
          if (selectedSession()) refreshEvents();
          return;
        }
        if (action === "events-refresh") {
          await refreshEvents();
          return;
        }
        if (action === "artifacts-refresh") {
          await refreshArtifacts();
          toast("产物列表已更新");
          return;
        }
        if (!session) {
          toast("请先选择会话", "error");
          return;
        }
        if (action === "share") {
          $("#shareForm").reset();
          $("#shareForm").querySelector('option[value="controller"]').disabled = !supportsControl(session);
          $("#shareForm").hidden = false;
          $("#shareResult").hidden = true;
          $("#shareModal").hidden = false;
          return;
        }
        if (action === "revoke") {
          try { await postAction("revoke",{}); $("#shareModal").hidden = true; toast("分享已撤销"); }
          catch(err){toast(errorText(err),"error");}
          return;
        }
        if (action === "share-close") {
          $("#shareModal").hidden = true;
          return;
        }
        if (action === "share-copy") {
          try {
            await navigator.clipboard.writeText($("#shareToken").textContent);
            toast("链接已复制");
          } catch (_) {
            toast("无法访问剪贴板，请手动复制链接", "error");
          }
          return;
        }

        state.busy = true;
        if (action === "release") setInputConnection(false);
        renderSelection();
        try {
          if (action === "takeover") {
            var result = await postAction("takeover", {});
            await refreshSessions();
            if (result && result.id != null) {
              state.selectedId = String(result.id);
              renderSessionList();
              renderSelection();
              startFramePolling();
              refreshEvents();
            }
            toast("已开启新的交互桌面");
            return;
          }
          if (action === "stop") {
            await postAction("stop", {});
            state.sessions = state.sessions.filter(function (item) { return String(item.id) !== String(session.id); });
            state.selectedId = state.sessions.length ? String(state.sessions[0].id) : "";
            renderSessionList();
            renderSelection();
            startFramePolling();
            refreshEvents();
            toast("会话已停止");
            return;
          }
          await postAction(action, {});
          if (action === "snapshot") {
            toast("截图请求已提交");
            await Promise.all([refreshEvents(), refreshArtifacts()]);
          } else if (action === "claim") {
            toast("已申请控制权");
            await refreshEvents();
          } else if (action === "release") {
            toast("已释放控制权");
            await refreshEvents();
          } else if (action === "record") {
            toast("录制已开始");
          } else if (action === "finish") {
            toast("录制已结束");
            await refreshArtifacts();
          }
          await refreshSessions();
          renderSelection();
        } catch (error) {
          toast(errorText(error), "error");
        } finally {
          state.busy = false;
          renderSelection();
        }
      }

      async function sendInput(action, body) {
        if (!canInteract()) {
          toast("请先在交互桌面申请控制权", "error");
          return;
        }
        try {
          await postAction(action, body, state.inputConnection.signal);
        } catch (error) {
          if (error.name !== "AbortError") toast(errorText(error), "error");
        }
      }

      function screenGeometry() {
        var rect = screenViewport.getBoundingClientRect();
        var width = frameImage.naturalWidth;
        var height = frameImage.naturalHeight;
        if (!width || !height) return null;
        var scale = Math.min(rect.width / width, rect.height / height);
        var drawWidth = width * scale;
        var drawHeight = height * scale;
        return {
          left: rect.left + (rect.width - drawWidth) / 2,
          top: rect.top + (rect.height - drawHeight) / 2,
          width: drawWidth,
          height: drawHeight,
          imageWidth: width,
          imageHeight: height
        };
      }

      function normalizedPoint(clientX, clientY) {
        var geometry = screenGeometry();
        if (!geometry || clientX < geometry.left || clientY < geometry.top ||
            clientX > geometry.left + geometry.width || clientY > geometry.top + geometry.height) return null;
        return {
          x: Math.max(0, Math.min(1, (clientX - geometry.left) / geometry.width)),
          y: Math.max(0, Math.min(1, (clientY - geometry.top) / geometry.height))
        };
      }

      function sendKey(key) {
        if (!canInteract()) return;
        sendInput("key", { key: key });
      }

      function queueTouch(gesture, phase, point) {
        if (phase === "touchMove") {
          const alreadyQueued = gesture.pendingMove !== null;
          gesture.pendingMove = point;
          if (alreadyQueued) return;
        }
        state.touchQueue = state.touchQueue.then(async function () {
          if (gesture.signal.aborted || state.token !== gesture.token ||
              state.selectedId !== gesture.sessionId || !canInteract()) return;
          if (phase === "touchMove") {
            point = gesture.pendingMove;
            gesture.pendingMove = null;
          }
          await requestJson(encodeURIComponent(gesture.sessionId) + "/touch", {
            method: "POST", body: { x: point.x, y: point.y, phase: phase }, signal: gesture.signal
          });
        }).catch(function (error) {
          if (!gesture.signal.aborted && state.token === gesture.token && state.selectedId === gesture.sessionId) {
            toast(errorText(error), "error");
          }
        });
      }

      screenViewport.addEventListener("pointerdown", function (event) {
        if (!canInteract() || state.pointerStart || !event.isPrimary) return;
        var point = normalizedPoint(event.clientX, event.clientY);
        if (!point) return;
        screenViewport.focus({ preventScroll: true });
        screenViewport.setPointerCapture(event.pointerId);
        state.pointerStart = {
          point: point,
          x: event.clientX,
          y: event.clientY,
          sendTouch: event.pointerType === "touch" &&
            selectedSession().runtime !== "native" && selectedSession().runtime !== "android",
          pointerId: event.pointerId,
          sessionId: state.selectedId,
          token: state.token,
          signal: state.inputConnection.signal,
          pendingMove: null
        };
        if (state.pointerStart.sendTouch) {
          queueTouch(state.pointerStart, "touchStart", point);
        }
        event.preventDefault();
      });

      screenViewport.addEventListener("pointermove", function (event) {
        var start = state.pointerStart;
        if (!start || start.pointerId !== event.pointerId || !start.sendTouch) return;
        var point = normalizedPoint(event.clientX, event.clientY);
        if (point) queueTouch(start, "touchMove", point);
        event.preventDefault();
      });

      screenViewport.addEventListener("pointerup", function (event) {
        var start = state.pointerStart;
        if (!start || start.pointerId !== event.pointerId) return;
        state.pointerStart = null;
        var end = normalizedPoint(event.clientX, event.clientY);
        if (start.sendTouch) {
          queueTouch(start, end ? "touchEnd" : "touchCancel", end || start.point);
          event.preventDefault();
          return;
        }
        if (!end) return;
        var dx = event.clientX - start.x;
        var dyPixels = event.clientY - start.y;
        var distance = Math.sqrt(dx * dx + dyPixels * dyPixels);
        if (distance > 9) {
          sendInput("drag", { x: start.point.x, y: start.point.y, toX: end.x, toY: end.y });
        } else {
          sendInput("click", { x: end.x, y: end.y });
        }
        event.preventDefault();
      });

      function cancelPointer(event) {
        var start = state.pointerStart;
        if (!start || start.pointerId !== event.pointerId) return;
        if (start.sendTouch) {
          queueTouch(start, "touchCancel", start.point);
        }
        state.pointerStart = null;
      }
      screenViewport.addEventListener("pointercancel", cancelPointer);
      screenViewport.addEventListener("lostpointercapture", cancelPointer);
      screenViewport.addEventListener("keydown", function (event) {
        if (!canInteract() || event.target !== screenViewport || event.isComposing) return;
        if (event.ctrlKey || event.metaKey || event.altKey) return;
        event.preventDefault();
        sendKey(event.key);
      });
      screenViewport.addEventListener("wheel", function (event) {
        if (!canInteract()) return;
        var point = normalizedPoint(event.clientX, event.clientY);
        var geometry = screenGeometry();
        if (!point || !geometry) return;
        event.preventDefault();
        var dy = Math.round(event.deltaY * geometry.imageHeight / geometry.height);
        sendInput("scroll", { x: point.x, y: point.y, dy: dy });
      }, { passive: false });

      $("#typeForm").addEventListener("submit", function (event) {
        event.preventDefault();
        var input = $("#typeInput");
        if (!input.value || !canInteract()) return;
        var text = input.value;
        sendInput("type", { text: text }).then(function () {
          input.value = "";
          screenViewport.focus({ preventScroll: true });
        });
      });

      var startForm = $("#startForm");
      var androidConfigLoadedFor = "";
      var androidAvailableAvds = [];
      function updateStartRuntime() {
        var runtime = startForm.elements.runtime.value;
        var browser = runtime === "browser" || runtime === "desktop" || runtime === "realtime";
        startForm.querySelectorAll("[data-browser-field]").forEach(function (field) {
          field.hidden = !browser;
          field.querySelector("input").disabled = !browser;
        });
        $("#enqueueField").hidden = runtime !== "browser";
        startForm.elements.enqueue.disabled = runtime !== "browser";
        $("#modeField").hidden = runtime !== "native" && runtime !== "android";
        $("#nativeConfigHint").hidden = runtime !== "native";
        $("#androidConfigHint").hidden = runtime !== "android";
        var androidPanel = $("#androidConfigPanel");
        androidPanel.hidden = runtime !== "android";
        androidPanel.querySelectorAll("input,select,button").forEach(function (control) {
          control.disabled = runtime !== "android";
        });
        $("#saveAndroidConfig").disabled = runtime !== "android" ||
          androidConfigLoadedFor !== startForm.elements.project.value.trim();
      }
      startForm.elements.runtime.addEventListener("change", updateStartRuntime);
      updateStartRuntime();
      startForm.elements.project.addEventListener("input", function () {
        var project = startForm.elements.project.value.trim();
        if (androidConfigLoadedFor && androidConfigLoadedFor !== project) {
          androidConfigLoadedFor = "";
          androidAvailableAvds = [];
          $("#androidConfigStatus").textContent = "项目名称已变更，请重新读取配置。";
        }
        updateStartRuntime();
      });
      $("#loadAndroidConfig").addEventListener("click", async function () {
        var project = startForm.elements.project.value.trim();
        var status = $("#androidConfigStatus");
        var avd = $("#androidAvd");
        var button = $("#loadAndroidConfig");
        if (!/^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$/u.test(project)) {
          status.textContent = "请先输入有效的项目名称。";
          return;
        }
        button.disabled = true;
        status.textContent = "正在读取配置和 AVD…";
        try {
          var result = await requestJson("projects/" + encodeURIComponent(project) + "/android");
          avd.replaceChildren(new Option("选择 AVD", ""));
          androidAvailableAvds = Array.isArray(result.avds) ? result.avds : [];
          androidAvailableAvds.forEach(function (name) { avd.add(new Option(name, name)); });
          var config = result.config || {};
          if (config.avd && !Array.from(avd.options).some(function (option) { return option.value === config.avd; })) {
            avd.add(new Option(config.avd + "（当前不可用）", config.avd, true, true));
            avd.options[avd.options.length - 1].disabled = true;
          } else if (config.avd) {
            avd.value = config.avd;
          }
          $("#androidApk").value = config.apk || "";
          $("#androidPackage").value = config.package || "";
          androidConfigLoadedFor = project;
          status.textContent = (result.configured ? "已读取项目配置。" : "项目尚未配置。") +
            (result.avds && result.avds.length ? " 可用 AVD：" + result.avds.join("、") : " 尚未发现可用 AVD。");
          updateStartRuntime();
        } catch (error) {
          androidConfigLoadedFor = "";
          status.textContent = errorText(error);
          updateStartRuntime();
        } finally {
          button.disabled = startForm.elements.runtime.value !== "android";
        }
      });
      $("#saveAndroidConfig").addEventListener("click", async function () {
        var project = startForm.elements.project.value.trim();
        var avd = $("#androidAvd").value;
        var apk = $("#androidApk").value.trim();
        var packageName = $("#androidPackage").value.trim();
        var status = $("#androidConfigStatus");
        var button = $("#saveAndroidConfig");
        if (androidConfigLoadedFor !== project || !androidAvailableAvds.includes(avd) ||
            !apk.startsWith("/") || !packageName) {
          status.textContent = "请读取配置并填写有效的 AVD、绝对 APK 路径和包名。";
          return;
        }
        button.disabled = true;
        status.textContent = "正在保存 Android 配置…";
        try {
          await requestJson("projects/" + encodeURIComponent(project) + "/android", {
            method: "PUT", body: { avd: avd, apk: apk, package: packageName }
          });
          status.textContent = "Android 配置已保存，可以启动体验会话。";
        } catch (error) {
          status.textContent = errorText(error);
        } finally {
          updateStartRuntime();
        }
      });
      startForm.addEventListener("submit", async function (event) {
        event.preventDefault();
        if (!canManage()) {
          toast("当前令牌没有创建会话的权限", "error");
          return;
        }
        var form = event.currentTarget;
        var data = new FormData(form);
        var submit = $("#startSubmit");
        submit.disabled = true;
        submit.textContent = "正在启动…";
        try {
          var runtime = data.get("runtime");
          var queued = runtime === "browser" && data.has("enqueue");
          var body = { project: String(data.get("project") || "").trim() };
          if (runtime === "native" || runtime === "android") {
            body.runtime = runtime;
            body.mode = String(data.get("mode") || "desktop");
          } else {
            body.target = String(data.get("target") || "").trim();
            body.profile = String(data.get("profile") || "").trim();
            if (runtime === "desktop") body.mode = "desktop";
            if (runtime === "realtime") body.mode = "realtime";
          }
          var result = await requestJson(queued ? "queue":"start", {
            method: "POST",
            body: body
          });
          form.reset();
          updateStartRuntime();
          if (queued) { await refreshCapacity(); toast("已加入队列"); return; }
          await refreshSessions();
          if (result && result.id != null) {
            state.selectedId = String(result.id);
            renderSessionList();
            renderSelection();
            startFramePolling();
            refreshEvents();
          }
          toast("会话已启动");
        } catch (error) {
          toast(errorText(error), "error");
        } finally {
          submit.disabled = false;
          submit.textContent = "启动会话";
        }
      });

      $("#shareForm").addEventListener("submit", async function (event) {
        event.preventDefault();
        var session = selectedSession();
        if (!session) return;
        var role = String(new FormData(event.currentTarget).get("role") || "viewer");
        var submit = event.currentTarget.querySelector('button[type="submit"]');
        submit.disabled = true;
        try {
          var result = await requestJson(encodeURIComponent(session.id) + "/share", {
            method: "POST",
            body: { role: role }
          });
          if (!result || !result.token) throw new Error("服务没有返回分享令牌");
          $("#shareForm").hidden = true;
          $("#shareToken").textContent = location.origin + "/#token=" + encodeURIComponent(result.token);
          $("#shareResult").hidden = false;
        } catch (error) {
          toast(errorText(error), "error");
        } finally {
          submit.disabled = false;
        }
      });

      document.addEventListener("click", function (event) {
        var selectButton = event.target.closest("[data-select]");
        if (selectButton) {
          state.selectedId = selectButton.getAttribute("data-select") || "";
          renderSessionList();
          renderSelection();
          startFramePolling();
          refreshEvents();
          return;
        }
        var downloadButton = event.target.closest("[data-download]");
        if (downloadButton) {
          downloadArtifact(downloadButton.getAttribute("data-download"));
          return;
        }
        var keyButton = event.target.closest("[data-key]");
        if (keyButton) {
          sendKey(keyButton.getAttribute("data-key"));
          screenViewport.focus({ preventScroll: true });
          return;
        }
        var actionButton = event.target.closest("[data-action]");
        if (actionButton) {
          var action = actionButton.getAttribute("data-action");
          if (action === "scroll-up" || action === "scroll-down") {
            var center = { x: 0.5, y: 0.5, dy: action === "scroll-up" ? -480 : 480 };
            sendInput("scroll", center);
            screenViewport.focus({ preventScroll: true });
          } else {
            performAction(action);
          }
          return;
        }
        var navButton = event.target.closest("[data-scroll]");
        if (navButton) {
          var target = document.getElementById(navButton.getAttribute("data-scroll"));
          if (target) target.scrollIntoView({ behavior: "smooth", block: "start" });
          document.querySelectorAll(".nav-link").forEach(function (button) { button.classList.toggle("active", button === navButton); });
        }
      });

      $("#evidenceSearch").addEventListener("submit", async function (event) {
        event.preventDefault();
        const project = event.currentTarget.elements.project.value;
        const path = "project-evidence/" + encodeURIComponent(project);
        const runs = $("#evidenceRuns");
        const detail = $("#evidenceDetail");
        runs.replaceChildren();
        detail.replaceChildren();
        const pending = document.createElement("p");
        pending.textContent = "正在读取验收历史…";
        runs.appendChild(pending);
        try {
          const records = await requestJson(path);
          if (!pending.isConnected) return;
          if (!records.length) pending.textContent = "该项目暂无保留的验收记录。";
          else pending.remove();
          for (const record of records) {
            const button = document.createElement("button");
            button.type = "button";
            button.className = "btn compact";
            const date = new Date(record.started * 1000).toLocaleString();
            button.textContent = date + (record.pinned ? " · 长期保留" : "") + " · " + record.id;
            button.addEventListener("click", () => showEvidence(path, record.id));
            runs.appendChild(button);
          }
        } catch (error) {
          pending.textContent = errorText(error);
        }
      });

      async function showEvidence(projectPath, id) {
        const path = projectPath + "/" + encodeURIComponent(id);
        const detail = $("#evidenceDetail");
        const pending = document.createElement("p");
        pending.textContent = "正在读取验收证据…";
        detail.replaceChildren(pending);
        try {
          const evidence = await requestJson(path);
          if (!pending.isConnected) return;
          const retention = document.createElement("button");
          retention.type = "button";
          retention.className = "btn compact";
          retention.textContent = evidence.pinned ? "取消长期保留" : "长期保留证据";
          retention.addEventListener("click", async () => {
            retention.disabled = true;
            try {
              await requestJson(path + "/retention", { method: "PUT", body: { pinned: !evidence.pinned } });
              await showEvidence(projectPath, id);
            } catch (error) {
              retention.disabled = false;
              alert(errorText(error));
            }
          });
          renderEvidenceArtifacts(detail, evidence.artifacts, path + "/artifacts");
          detail.insertBefore(retention, detail.firstChild);
          detail.appendChild(evidenceShareTools(id, evidence.artifacts.length > 0));
        } catch (error) {
          pending.textContent = errorText(error);
        }
      }

      function renderEvidenceArtifacts(list, artifacts, path) {
        list.replaceChildren();
        if (!artifacts.length) {
          list.textContent = "暂无保留的证据文件。";
          return;
        }
        for (const artifact of artifacts) {
          const row = document.createElement("div");
          row.className = "artifact-item";
          const info = document.createElement("div");
          info.className = "artifact-info";
          const name = document.createElement("div");
          name.className = "artifact-name";
          name.textContent = artifact.name;
          name.title = artifact.name;
          const size = document.createElement("div");
          size.className = "artifact-size";
          size.textContent = formatSize(artifact.size);
          const status = document.createElement("p");
          status.className = "panel-caption";
          status.setAttribute("role", "status");
          info.append(name, size, status);
          const button = document.createElement("button");
          button.type = "button";
          button.className = "btn compact";
          button.textContent = artifact.name.endsWith(".mp4") ? "播放" : artifact.name.endsWith(".png") ? "预览" : "下载";
          button.setAttribute("aria-label", button.textContent + " " + artifact.name);
          button.addEventListener("click", async () => {
            button.disabled = true;
            status.textContent = "";
            try {
              await downloadArtifact(artifact.name, path + "/" + encodeURIComponent(artifact.name), error => {
                status.textContent = errorText(error);
              });
            } finally {
              button.disabled = false;
            }
          });
          row.append(info, button);
          list.appendChild(row);
        }
      }

      function evidenceShareTools(id, hasArtifacts) {
        const tools = $("#evidenceShareTools").content.firstElementChild.cloneNode(true);
        const generate = tools.querySelector("[data-evidence-share]");
        const revoke = tools.querySelector("[data-evidence-revoke]");
        const copyRow = tools.querySelector("[data-evidence-copy-row]");
        const copy = tools.querySelector("[data-evidence-copy]");
        const link = tools.querySelector("input");
        const status = tools.querySelector("[role=status]");
        const path = encodeURIComponent(id);
        generate.disabled = !hasArtifacts;
        generate.addEventListener("click", async () => {
          generate.disabled = revoke.disabled = true;
          status.textContent = "";
          try {
            const result = await requestJson(path + "/share", { method: "POST", body: { scope: "evidence" } });
            if (!result || !result.token) throw new Error("服务没有返回分享令牌");
            link.value = location.origin + "/#token=" + encodeURIComponent(result.token);
            link.hidden = copyRow.hidden = false;
            status.textContent = "链接在一小时内有效。";
          } catch (error) {
            status.textContent = errorText(error);
          } finally {
            generate.disabled = revoke.disabled = false;
          }
        });
        revoke.addEventListener("click", async () => {
          generate.disabled = revoke.disabled = true;
          status.textContent = "";
          try {
            await requestJson(path + "/revoke", { method: "POST", body: {} });
            link.value = "";
            link.hidden = copyRow.hidden = true;
            status.textContent = "此记录的所有分享已撤销。";
          } catch (error) {
            status.textContent = errorText(error);
          } finally {
            generate.disabled = !hasArtifacts;
            revoke.disabled = false;
          }
        });
        copy.addEventListener("click", async () => {
          try {
            await navigator.clipboard.writeText(link.value);
            status.textContent = "链接已复制。";
          } catch (_) {
            link.focus();
            link.select();
            status.textContent = "无法访问剪贴板，请手动复制链接。";
          }
        });
        return tools;
      }

      async function downloadArtifact(name, path, onError = error => toast(errorText(error), "error")) {
        if (!name) return;
        const token = state.token;
        try {
          var blob = await requestBinary(path || "artifacts/" + encodeURIComponent(name));
          if (state.token !== token) return;
          var url = URL.createObjectURL(blob);
          if (name.endsWith(".mp4") || name.endsWith(".png")) {
            const dialog=document.createElement("dialog");
            const media=document.createElement(name.endsWith(".mp4")?"video":"img");
            media.src=url;
            if (media instanceof HTMLVideoElement) {
              media.controls = true;
              media.playsInline = true;
            } else {
              media.alt = name;
            }
            media.style.cssText="max-width:85vw;max-height:70vh;display:block";
            const download=document.createElement("a");
            download.href=url;
            download.download=name;
            download.textContent="下载";
            download.className="btn";
            const close=document.createElement("button");
            close.textContent="关闭";
            close.className="btn primary";
            close.onclick=()=>dialog.close();
            dialog.append(media,download,close);
            dialog.onclose = () => {
              if (media instanceof HTMLVideoElement) media.pause();
              media.removeAttribute("src");
              if (media instanceof HTMLVideoElement) media.load();
              URL.revokeObjectURL(url);
              dialog.remove();
            };
            document.body.appendChild(dialog);
            dialog.showModal();
            return;
          }
          var anchor = document.createElement("a");
          anchor.href = url;
          anchor.download = name;
          document.body.appendChild(anchor);
          anchor.click();
          anchor.remove();
          window.setTimeout(function () { URL.revokeObjectURL(url); }, 1000);
        } catch (error) {
          onError(error);
        }
      }

      exchangeProjectInput.value = localStorage.getItem("appbox.exchangeProject") || "";
      exchangeProjectInput.addEventListener("keydown", function (event) {
        if (event.key === "Enter") {
          event.preventDefault();
          refreshExchange();
        }
      });
      $("#exchangeRefresh").addEventListener("click", refreshExchange);
      $("#exchangeClear").addEventListener("click", async function () {
        var project = exchangeProject();
        if (!project || !window.confirm("清空项目 " + project + " 的全部交换文件？")) return;
        try {
          await requestJson(exchangePath(project), { method: "DELETE" });
          toast("已清空 " + project + " 的项目文件");
          await refreshExchange();
        } catch (error) {
          toast(errorText(error), "error");
        }
      });
      $("#exchangeUpload").addEventListener("change", async function (event) {
        var file = event.target.files && event.target.files[0];
        event.target.value = "";
        var project = exchangeProject();
        if (!file || !project) return;
        var status = $("#exchangeStatus");
        status.textContent = "正在上传 " + file.name + "…";
        try {
          var response = await fetch(apiUrl(exchangePath(project, file.name)), {
            method: "PUT",
            headers: {
              "Authorization": "Bearer " + state.token,
              "X-AppBox-Client": clientId,
              "Content-Type": "application/octet-stream"
            },
            body: file
          });
          var data = null;
          try { data = await response.json(); } catch (_) {}
          if (!response.ok) throw new Error(data && data.error ? data.error : "上传失败（HTTP " + response.status + "）");
          toast("已上传 " + file.name);
          await refreshExchange();
        } catch (error) {
          status.textContent = errorText(error);
          toast(errorText(error), "error");
        }
      });
      $("#exchangeList").addEventListener("click", function (event) {
        var download = event.target.closest("[data-exchange-download]");
        if (download) {
          downloadExchange(download.getAttribute("data-exchange-download"));
          return;
        }
        var remove = event.target.closest("[data-exchange-remove]");
        if (remove) removeExchange(remove.getAttribute("data-exchange-remove"));
      });

      $("#loginForm").addEventListener("submit", async function (event) {
        event.preventDefault();
        var input = event.currentTarget.elements.token;
        var token = input.value.trim();
        if (!token) return;
        var submit = $("#loginSubmit");
        submit.disabled = true;
        submit.textContent = "正在连接…";
        $("#loginError").textContent = "";
        try {
          const identity = await getMe(token);
          sessionStorage.setItem("appbox_token", token);
          input.value = "";
          await loadWorkspace(identity);
        } catch (error) {
          state.token = "";
          state.role = "";
          sessionStorage.removeItem("appbox_token");
          $("#loginError").textContent = errorText(error);
        } finally {
          submit.disabled = false;
          submit.textContent = "连接工作台";
        }
      });

      $("#logoutButton").addEventListener("click", logout);
      $("#sharedEvidenceLogout").addEventListener("click", logout);
      window.addEventListener("hashchange", function () {
        if (new URLSearchParams(window.location.hash.slice(1)).has("token")) {
          window.location.reload();
        }
      });

      async function initialize() {
        var fragmentToken = new URLSearchParams(window.location.hash.replace(/^#/, "")).get("token");
        if (fragmentToken) {
          sessionStorage.setItem("appbox_token", fragmentToken);
          window.history.replaceState(null, "", window.location.pathname + window.location.search);
        }
        var token = fragmentToken || sessionStorage.getItem("appbox_token") || "";
        if (!token) {
          showGate("");
          return;
        }
        try {
          const identity = await getMe(token);
          await loadWorkspace(identity);
        } catch (error) {
          state.token = "";
          state.role = "";
          sessionStorage.removeItem("appbox_token");
          showGate(errorText(error));
        }
      }

      initialize();
    })();
