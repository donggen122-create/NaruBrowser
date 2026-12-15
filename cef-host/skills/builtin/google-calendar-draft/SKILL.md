---
name: "google-calendar-draft"
description: "Google 캘린더 화면에서 사용자가 적어 준 일정 설명을 시간대나 종일 여부가 분명한 calendar-event-draft 초안으로 바꿀 때 사용한다."
siteSpecific: true
autoInject:
  url:
    - calendar.google.com/calendar
    - calendar.google.com/calendar/*
---

# 일정 초안 만들기

사용자가 준 일정 설명에서 제목·날짜·장소를 읽어 대화에 `calendar-event-draft` 카드 한 개를 작성한다. 시각이 있는 일정은 UTC 오프셋을 포함한다. 날짜나 시간대가 모호해서 일정이 달라질 때는 먼저 확인한다. 장소·참석자는 사용자가 제공한 경우에만 넣는다.

```calendar-event-draft
{"title":"디자인 검토","start":"2026-12-03T15:00:00+09:00","end":"2026-12-03T16:00:00+09:00","location":"3층 회의실","attendees":["team@example.test"]}
```

종일 일정의 `end`는 **행사가 있는 마지막 날짜**다. 12월 10일 하루만 열리면 시작일과 종료일에 모두 `2026-12-10`을 쓴다. 나루가 캘린더 파일을 저장할 때 종료 경계를 계산한다. 사용자는 카드에서 날짜를 검토하고 `.ics` 파일을 저장할 수 있다.
