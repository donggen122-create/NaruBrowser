"use strict";
// Link: /share#<account>/<id>/<generation>/<64 hex secret>. The fragment never leaves the
// browser except as the Authorization header of one same-origin read. Nothing is stored,
// copied or echoed, and all server text is inserted with textContent only.
(() => {
  const status = document.getElementById("status");
  const list = document.getElementById("messages");
  const heading = document.getElementById("title");
  const LABEL = { user: "사용자", assistant: "나루" };

  const fail = (message) => {
    status.textContent = message;
    status.className = "error";
    status.setAttribute("role", "alert");
  };

  const parts = /^#([A-Za-z0-9_-]{1,64})\/([A-Za-z0-9_-]{1,64})\/(0|[1-9][0-9]{0,18})\/([0-9a-f]{64})$/.exec(
    location.hash
  );
  if (!parts) {
    fail("올바르지 않은 링크입니다. 공유받은 전체 주소를 다시 열어 주세요.");
    return;
  }
  const [, account, id, generation, secret] = parts;

  const valid = (data) =>
    data !== null &&
    typeof data === "object" &&
    typeof data.title === "string" &&
    Array.isArray(data.messages) &&
    data.messages.every(
      (m) => m !== null && typeof m === "object" && (m.role === "user" || m.role === "assistant") && typeof m.text === "string"
    );

  const render = (data) => {
    heading.textContent = data.title;
    document.title = data.title + " · 나루";
    for (const message of data.messages) {
      const item = document.createElement("li");
      item.className = message.role;
      const role = document.createElement("span");
      role.className = "role";
      role.textContent = LABEL[message.role];
      const text = document.createElement("p");
      text.className = "text";
      text.textContent = message.text;
      item.append(role, text);
      list.append(item);
    }
    status.textContent = "읽기 전용 공유 대화입니다.";
  };

  const url = "/v1/public/shares/" + account + "/" + id + "/" + generation;
  fetch(url, {
    method: "GET",
    headers: { Authorization: "Bearer " + secret },
    credentials: "omit",
    redirect: "error",
    referrerPolicy: "no-referrer",
    cache: "no-store",
    mode: "same-origin",
  })
    .then((response) => {
      if (response.status === 404) {
        fail("이 링크는 만료되었거나 폐기되었거나 올바르지 않습니다.");
        return null;
      }
      if (!response.ok) {
        throw new Error("status");
      }
      return response.json();
    })
    .then((data) => {
      if (data === null) {
        return;
      }
      if (!valid(data)) {
        throw new Error("shape");
      }
      render(data);
    })
    .catch(() => fail("대화를 불러오지 못했습니다. 잠시 후 다시 시도해 주세요."));
})();
