---
name: "github-release-notes"
description: "사용자가 연 GitHub 공개 릴리스 목록이나 릴리스 태그 페이지를 읽고 이름, 태그, 안정판·시험판 구분, 변경 요점, 호환성 안내를 정리할 때 사용한다."
siteSpecific: true
autoInject:
  url:
    - "github.com/{segment}/{segment}/releases"
    - "github.com/{segment}/{segment}/releases/tag/*"
---

# GitHub 릴리스 읽기

사용자가 연 공개 릴리스나 붙여 준 발췌에서 제목·태그·게시일을 읽는다. 화면의 `Latest`와 `Pre-release` 표기를 구별한다. 표기가 없으면 안정판 여부를 비워 둔다.

버전별로 사용자가 체감할 변경과 호환성 조건을 정리한다. 예를 들어 최소 운영체제가 달라졌다면 릴리스 본문에 적힌 버전을 옮긴다. 목록에서 본문 일부만 보이면 어느 버전의 어느 부분을 읽었는지 밝힌다. 사용자가 특정 버전을 골랐다면 그 버전에 집중한다.
