/**
 * background.js —— 扩展的“接线员”（运行在浏览器后台 Service Worker 中）
 *
 * 它的职责只有两件事：
 * 1. 主动通过 WebSocket 连接本地 求职助手 程序（ws://127.0.0.1:8775）
 * 2. 收到 求职助手 发来的 JSON 指令后，转发给当前打开的网页（content.js），再把结果传回 求职助手
 *
 * 注意：background.js 自己碰不到网页里的按钮和文字，必须靠 chrome.tabs.sendMessage 委托 content.js 去干活。
 */

// The executable generates this file locally. Never distribute a paired directory.
importScripts("pairing.js");
let ws = null, reconnectTimer = null, paired = false;
const bytes = s => Uint8Array.from(atob(s), c => c.charCodeAt(0));
const encode = b => btoa(String.fromCharCode(...new Uint8Array(b)));
const signingKey = crypto.subtle.importKey("raw", bytes(PAIR_KEY),
  {name:"HMAC",hash:"SHA-256"}, false, ["sign","verify"]);

function connectToApp() {
  if (ws) return;
  let socket;
  try { socket = new WebSocket(WS_URL); }
  catch { scheduleReconnect(); return; }
  ws = socket;
  let step = "challenge", server, client;
  const proof = role => new TextEncoder().encode(["JobDeliver/v1",role,server,client].join("/"));
  const timeout = setTimeout(() => socket.close(), 6000);
  socket.onmessage = async event => {
    if (ws !== socket) return;
    try {
      if (step === "challenge") {
        step = "signing";
        server = event.data;
        if (server.length !== 44 || bytes(server).length !== 32) throw Error();
        client = encode(crypto.getRandomValues(new Uint8Array(32)));
        const tag = await crypto.subtle.sign("HMAC", await signingKey, proof("extension"));
        step = "verify";
        socket.send(client+"."+encode(tag));
        return;
      }
      if (step === "verify") {
        step = "verifying";
        if (event.data.length !== 44 ||
            !await crypto.subtle.verify("HMAC", await signingKey, bytes(event.data), proof("app"))) throw Error();
        if (ws !== socket) return;
        clearTimeout(timeout);
        step = "ready";
        paired = true;
        socket.send(JSON.stringify({type:"hello",client:"JobDeliver"}));
        return;
      }
      if (step !== "ready") throw Error();
      const req = JSON.parse(event.data);
      const result = await handleCommand(req);
      if (socket === ws) safeSend({id:req.id,...result});
    } catch { socket.close(); }
  };
  socket.onclose = () => {
    clearTimeout(timeout);
    if (ws === socket) {
      ws = null;
      paired = false;
      scheduleReconnect();
    }
  };
  socket.onerror = () => socket.close();
}

/** 安排 2 秒后重新连接 求职助手 */
function scheduleReconnect() {
  if (reconnectTimer) return;
  reconnectTimer = setTimeout(() => {
    reconnectTimer = null;
    connectToApp();
  }, 2000);
}

/** 安全发送 JSON 给 求职助手（只有在连接打开时才发，避免报错） */
function safeSend(obj) {
  if (paired && ws && ws.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify(obj));
  }
}

/**
 * 等待指定标签页加载完成（status === "complete"），超过 timeoutMs 毫秒自动返回，避免卡死
 */
function waitTabLoaded(tabId, timeoutMs = 15000) {
  return new Promise((resolve) => {
    let finished = false;
    const done = () => {
      if (finished) return;
      finished = true;
      chrome.tabs.onUpdated.removeListener(onUpdated);
      clearTimeout(timer);
      resolve();
    };
    const onUpdated = (updatedTabId, changeInfo) => {
      if (updatedTabId === tabId && changeInfo.status === "complete") {
        done();
      }
    };
    chrome.tabs.onUpdated.addListener(onUpdated);
    chrome.tabs
      .get(tabId)
      .then((t) => {
        if (t && t.status === "complete") done();
      })
      .catch(() => {});
    const timer = setTimeout(done, timeoutMs);
  });
}

/**
 * 把指令路由到对应的处理逻辑：
 * - tabs / open_tab / close_tab / notify / goto：标签页或浏览器级操作，由 background.js 直接处理
 * - 其余指令（observe / collect_jobs / click / type / upload_image 等）：转发给目标标签页的 content.js
 *   如果指令里指定了 req.tab_id，则精准发给该标签页；否则默认发给当前激活标签页
 */
async function handleCommand(req) {
  try {
    // 指令 0：查询当前扩展版本信息
    if (req.cmd === "ext_info") {
      return {
        ok: true,
        ext_version: chrome.runtime.getManifest().version,
        extension_id: chrome.runtime.id
      };
    }

    // 指令 0.5：热重载当前扩展（无需手动打开 chrome://extensions 点击刷新）
    if (req.cmd === "reload_extension") {
      setTimeout(() => {
        try {
          chrome.runtime.reload();
        } catch {
          // 忽略重载瞬间的异常
        }
      }, 120);
      return { ok: true, message: "扩展将在 120ms 后自动重新加载并重连 WebSocket" };
    }

    // 指令 0.6：置顶指定标签页与所属窗口
    if (req.cmd === "focus_tab") {
      if (req.tab_id) {
        try {
          const updated = await chrome.tabs.update(req.tab_id, { active: true });
          if (updated?.windowId) {
            await chrome.windows.update(updated.windowId, { focused: true });
          }
          return { ok: true, tab_id: req.tab_id };
        } catch (err) {
          return { ok: false, error: String(err?.message || err) };
        }
      }
      return { ok: false, error: "缺少 tab_id 参数" };
    }

    // 指令 1：列出当前浏览器窗口的所有标签页
    if (req.cmd === "tabs") {
      const tabs = await chrome.tabs.query({ currentWindow: true });
      return {
        ok: true,
        tabs: tabs.map((t) => ({ id: t.id, active: t.active, title: t.title, url: t.url }))
      };
    }

    // 指令 2：在新标签页打开指定网址（用于在不破坏列表页的情况下打开单个岗位详情）
    if (req.cmd === "open_tab") {
      if (!req.url) return { ok: false, error: "缺少 url 参数" };
      const tab = await chrome.tabs.create({ url: req.url, active: req.active !== false });
      await waitTabLoaded(tab.id, req.timeout_ms || 15000);
      return { ok: true, tab_id: tab.id, url: req.url };
    }

    // 指令 3：关闭指定标签页（若未传 tab_id，则关闭当前激活标签页）
    if (req.cmd === "close_tab") {
      let targetId = req.tab_id;
      if (!targetId) {
        const [activeTab] = await chrome.tabs.query({ active: true, lastFocusedWindow: true });
        targetId = activeTab?.id;
      }
      if (!targetId) return { ok: false, error: "未找到可关闭的标签页" };
      await chrome.tabs.remove(targetId);
      return { ok: true, message: `已关闭标签页 ${targetId}` };
    }

    // 指令 4：发送浏览器桌面通知并置顶目标标签页与所属窗口（检测到风控验证时提醒用户手动处理）
    if (req.cmd === "notify") {
      if (req.tab_id) {
        try {
          const updated = await chrome.tabs.update(req.tab_id, { active: true });
          if (updated?.windowId) {
            await chrome.windows.update(updated.windowId, { focused: true });
          }
        } catch {
          // 忽略标签页已关闭的情况
        }
      }
      // 1x1 透明 PNG DataURL，Chrome notifications API 要求必须提供 iconUrl
      const iconUrl =
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+ip1sAAAAASUVORK5CYII=";
      chrome.notifications.create({
        type: "basic",
        iconUrl,
        title: req.title || "Mini Chrome Agent 需要人工验证",
        message: req.message || "当前页面未检测到预期元素，请在浏览器完成验证后等待脚本自动继续。",
        priority: 2
      });
      return { ok: true };
    }

    if (req.cmd === "boss_check_chat") {
      const tabs = (await chrome.tabs.query({url:"https://www.zhipin.com/web/geek/chat*"}))
        .filter(t=>new URL(t.url).pathname === "/web/geek/chat" && !t.discarded);
      if (tabs.length !== 1) return {ok:false,error:"请只保留一个 BOSS 聊天页，并打开勾选岗位的会话。"};
      return await sendToContentScript(tabs[0].id, req);
    }

    // 确定目标标签页：优先使用指定的 req.tab_id，否则取当前激活标签页
    let tab;
    if (req.tab_id) {
      tab = await chrome.tabs.get(req.tab_id);
    } else {
      const [activeTab] = await chrome.tabs.query({ active: true, lastFocusedWindow: true });
      tab = activeTab;
    }

    if (!tab || !tab.id) {
      return { ok: false, error: "没找到目标 Chrome 标签页，请先点一下浏览器窗口。" };
    }

    // 指令 5：让目标标签页跳转到指定网址
    if (req.cmd === "goto") {
      if (!req.url) return { ok: false, error: "缺少 url 参数" };
      await chrome.tabs.update(tab.id, { url: req.url });
      await waitTabLoaded(tab.id, req.timeout_ms || 15000);
      return { ok: true, tab_id: tab.id, message: `已跳转到 ${req.url}` };
    }

    // Chrome 内部页面（如设置页、扩展管理页）受浏览器安全策略保护，禁止注入脚本
    if (!tab.url || tab.url.startsWith("chrome://") || tab.url.startsWith("edge://")) {
      return {
        ok: false,
        error: `当前标签页是浏览器内部页面（${tab.url || "未知"}），无法读取内容。请切到一个普通网页再试。`
      };
    }

    // Refresh only this exact vacancy, once, before any text or image is sent.
    if (req.cmd === "boss_refresh_detail") {
      const target = new URL(req.url), live = new URL(tab.url);
      if (!req.tab_id || target.origin !== "https://www.zhipin.com" ||
          live.origin !== target.origin || live.pathname !== target.pathname ||
          !live.pathname.startsWith("/job_detail/")) return {ok:false,error:"职位页面已切换"};
      const guard = await chrome.tabs.sendMessage(tab.id,{cmd:"boss_verify_popup",url:req.url});
      if (!guard?.ok || guard.status !== "first_popup") return guard || {ok:false,error:"弹窗未确认"};
      await chrome.tabs.reload(tab.id);
      await waitTabLoaded(tab.id);
      return {ok:true,status:"refreshed"};
    }

    // 网页级指令转发给目标标签页里的 content.js
    // A lost response must never cause a second send.
    if (req.cmd.startsWith("boss_") || (req.cmd === "check_job" && req.click)) {
      if (!req.tab_id || new URL(tab.url).hostname !== "www.zhipin.com")
        return {ok:false, error:"聊天标签页已切换"};
      return await chrome.tabs.sendMessage(tab.id,req);
    }
    return await sendToContentScript(tab.id, req);
  } catch (err) {
    return { ok: false, error: String(err?.message || err) };
  }
}

/**
 * 向指定标签页的 content.js 发送消息
 * 贴心兜底：如果这个网页是在“加载扩展之前”就打开的，content.js 还没注入进去，
 * 这里会自动补注入一次 content.js 再重试，省去手动刷新网页的麻烦。
 */
async function sendToContentScript(tabId, req) {
  try {
    return await chrome.tabs.sendMessage(tabId, req);
  } catch (err) {
    // 典型报错 "Could not establish connection. Receiving end does not exist."
    // 说明目标页面还没加载 content.js，立即动态注入一次
    await chrome.scripting.executeScript({
      target: { tabId },
      files: ["graduation.js", "content.js"]
    });
    return await chrome.tabs.sendMessage(tabId, req);
  }
}

/**
 * 在页面 MAIN world 将智联 div.job-card 的 Vue job 属性同步到 DOM data-zl-* 属性，
 * 供隔离世界的 content.js 直接读取完整岗位名、公司名、薪资与唯一 jobNumber（即使标签页未激活）。
 */
async function annotateZhilianCardsInMainWorld(tabId) {
  try {
    const results = await chrome.scripting.executeScript({
      target: { tabId },
      world: "MAIN",
      func: () => {
        const cards = document.querySelectorAll("div.job-card");
        let count = 0;
        for (const card of cards) {
          const v = card.__vue__;
          const j = v && v._props ? v._props.job : null;
          if (!j) continue;
          if (j.number) card.dataset.zlId = String(j.number).trim();
          else if (j.jobId) card.dataset.zlId = String(j.jobId).trim();
          if (j.name) card.dataset.zlTitle = String(j.name).trim();
          if (j.companyName) card.dataset.zlCompany = String(j.companyName).trim();
          if (j.salary60 || j.salaryReal) {
            card.dataset.zlSalary = String(j.salary60 || j.salaryReal || "").trim();
          }
          const area = [j.workCity, j.cityDistrict, j.streetName].filter(Boolean).join(" ");
          if (area) card.dataset.zlArea = area;
          count += 1;
        }
        return count;
      }
    });
    return { ok: true, annotated: results?.[0]?.result || 0 };
  } catch (err) {
    return { ok: false, error: String(err?.message || err) };
  }
}

// 接收 content.js 发来的内部请求（如智联卡片 Vue 数据同步）
chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  if (msg && msg.internal === "annotate_zhilian" && sender?.tab?.id) {
    annotateZhilianCardsInMainWorld(sender.tab.id)
      .then((res) => sendResponse(res))
      .catch((err) => sendResponse({ ok: false, error: String(err?.message || err) }));
    return true;
  }
  return false;
});

/**
 * 保活心跳（非常关键的 Chrome MV3 知识点）：
 * Chrome 的后台 Service Worker 如果 30 秒没活动就会自动休眠，导致 WebSocket 断开。
 * 每 20 秒发一个极轻量的 ping 包，既能保活连接，又不消耗任何页面资源。
 */
setInterval(() => {
  if (paired && ws && ws.readyState === WebSocket.OPEN) {
    safeSend({ type: "ping" });
  } else {
    connectToApp();
  }
}, 20000);

// 扩展启动时立即尝试连接本地 求职助手
connectToApp();
