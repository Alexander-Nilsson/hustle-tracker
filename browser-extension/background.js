const ENDPOINT = "http://127.0.0.1:4242/api/ingest/browser";
let lastSentUrl = "";

function reportTab(tab) {
  if (!tab || !tab.url || !tab.active) return;
  if (!tab.url.startsWith("http://") && !tab.url.startsWith("https://")) return;
  if (tab.incognito) return; // Never track private/incognito tabs
  if (tab.url === lastSentUrl) return;

  lastSentUrl = tab.url;
  fetch(ENDPOINT, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ url: tab.url, title: tab.title || null })
  }).catch(() => {});
}

chrome.tabs.onActivated.addListener(({ tabId }) => {
  chrome.tabs.get(tabId, reportTab);
});

chrome.tabs.onUpdated.addListener((_tabId, changeInfo, tab) => {
  if (tab.active && (changeInfo.url || changeInfo.status === "complete")) {
    reportTab(tab);
  }
});

chrome.windows.onFocusChanged.addListener((windowId) => {
  if (windowId === chrome.windows.WINDOW_ID_NONE) return;
  chrome.tabs.query({ active: true, windowId }, (tabs) => {
    if (tabs && tabs[0]) reportTab(tabs[0]);
  });
});
