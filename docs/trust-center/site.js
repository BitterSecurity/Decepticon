'use strict';
const byId = id => document.getElementById(id);
const text = (en, ko) => document.documentElement.lang === 'ko' ? ko : en;

function version(value) {
  const match = /^v?(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.exec(value.trim());
  return match && match.slice(1).map(BigInt);
}

const input = byId('version');
const verdict = byId('verdict');
const published = version(byId('compare').dataset.tag);
function compare() {
  const entered = version(input.value);
  input.setAttribute('aria-invalid', String(!entered));
  if (!entered) {
    verdict.textContent = text('Use a final version in X.Y.Z format. Preview builds cannot be compared here.', 'X.Y.Z 형식의 정식 버전을 입력하세요. 미리 보기 빌드는 비교할 수 없습니다.');
    input.focus();
    return;
  }
  const i = entered.findIndex((part, index) => part !== published[index]);
  if (i === -1) {
    verdict.textContent = text('Matches the final version in this snapshot. This does not certify safety.', '이 자료의 최신 정식 버전과 일치합니다. 안전성을 보증하지는 않습니다.');
  } else if (entered[i] > published[i]) {
    verdict.textContent = text('Newer than this snapshot. Check the live release record before drawing conclusions.', '이 자료보다 최신 버전입니다. 현재 릴리스 기록을 확인하세요.');
  } else {
    verdict.textContent = text('Older than the recorded final version. Review the security policy and advisories.', '기록된 최신 정식 버전보다 이전 버전입니다. 보안 정책과 권고를 확인하세요.');
  }
}
byId('version-check').hidden = false;
byId('compare').addEventListener('click', compare);
input.addEventListener('keydown', event => {
  if (event.key === 'Enter' && !event.isComposing) compare();
});
input.addEventListener('input', () => {
  input.removeAttribute('aria-invalid');
  verdict.textContent = '';
});
document.querySelector('a[href="#queue"]').addEventListener('click', () => {
  byId('queue').open = true;
});
const tour = byId('tour');
const steps = [
  ['release', text('Compare your version', '버전 비교'), text('Use the latest final tag and snapshot date together. Entering a version never sends it to a server.', '최신 정식 태그와 자료의 기준일을 함께 확인하세요. 입력한 버전은 서버로 전송되지 않습니다.')],
  ['security', text('Read a security notice', '보안 권고 읽기'), text('Expand a notice to see patch information. To report a new issue privately, use the disclosure panel.', '권고를 펼치면 패치 정보를 볼 수 있습니다. 새 보안 문제는 비공개 제보 창구를 이용하세요.')],
  ['privacy', text('Understand data sharing', '데이터 공유 이해하기'), text('Review the two optional telemetry levels, who receives the data and what is known about retention.', '두 가지 선택적 원격 측정 단계, 데이터 수신자와 보관 기간을 확인하세요.')],
];
let step = 0;
function showStep(index) {
  step = index;
  const [section, title, description] = steps[index];
  byId(section).scrollIntoView({block: 'start'});
  byId('progress').textContent = `${index + 1} / ${steps.length}`;
  byId('step-title').textContent = title;
  byId('step-text').textContent = description;
  byId('back').disabled = index === 0;
  byId('next').textContent = index === steps.length - 1 ? text('Finish', '완료') : text('Next', '다음');
  byId('step-title').focus();
}
if (typeof tour.showModal === 'function') {
  byId('guide').hidden = false;
  byId('step-title').tabIndex = -1;
  byId('guide').addEventListener('click', () => {
    tour.showModal();
    showStep(0);
  });
  byId('back').addEventListener('click', () => showStep(step - 1));
  byId('stop').addEventListener('click', () => tour.close());
  byId('next').addEventListener('click', () => {
    if (step + 1 < steps.length) showStep(step + 1);
    else {
      tour.close();
      byId('privacy').focus();
    }
  });
}
