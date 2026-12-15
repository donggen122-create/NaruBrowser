---
name: "draft-preview"
description: "메일, 메시지, 게시글, 일정 초안을 대화 안에서 검토할 때 사용한다. 받는 사람과 본문, 일정 시각을 구분해 보여 준다."
---

# 대화에서 초안 보여 주기

사용자가 초안 작성을 요청하면 답변에 해당 유형의 코드 블록을 한 개 넣는다. 블록 안에는 JSON 객체를 쓴다. 초안에 들어갈 문구를 그 안에 담고, 알려지지 않은 받는 사람이나 시간을 임의로 채우지 않는다. 보내기나 일정 생성 없이도 대화에서 내용을 검토할 수 있다.

```gmail-draft
{"to":["team@example.test"],"subject":"회의 시간 확인","body":"목요일 오후 3시에 뵐 수 있을까요?"}
```

| 블록 언어 | 필드 |
| --- | --- |
| `gmail-draft` | `to`, `cc`, `bcc`, `subject`, `body` |
| `imessage-draft`, `linkedin-message-draft` | `to`, `body` |
| `slack-message-draft` | `channel`, `text` |
| `discord-message-draft` | `channel`, `text` |
| `telegram-message-draft` | `chat`, `text` |
| `whatsapp-message-draft` | `to`, `text` |
| `x-tweet-draft`, `linkedin-post-draft` | `text` |
| `calendar-event-draft` | `title`, `start`, `end`, `location`, `attendees`, `description` |

복수의 수신자와 참석자는 문자열 배열로 쓴다. 메일 초안의 `to`, `cc`, `bcc`는 `a@example.test` 또는 `이름 <a@example.test>` 형식의 주소만 쓴다. 쉼표·따옴표·줄바꿈이 든 이름이나 주소가 불확실한 값은 파일로 저장할 수 없다. `subject`는 한 줄 문자열로 쓰고 줄바꿈은 `body`에만 쓴다. 필드는 비워 둘 수 있으며, 완성된 `gmail-draft` 카드의 저장 버튼을 사용자가 직접 눌러야 `.eml` 파일(보내지 않은 초안)이 저장된다. 일정 시각에는 사용자가 알려 준 날짜와 시간대를 포함한다. 본문의 줄바꿈은 JSON의 `\n`으로 표현한다. 초안 카드는 읽기 전용이다. 수정 요청을 받으면 바뀐 내용을 담은 카드를 다시 작성한다.
