"""Regenerate both static pages from public GitHub metadata: python3 refresh.py"""

import json
import re
from datetime import datetime, timezone
from html import escape
from pathlib import Path
from string import Template
from urllib.parse import quote
from urllib.request import Request, urlopen

ROOT = Path(__file__).resolve().parent
REPO = 'BitterSecurity/Decepticon'
WEB = f'https://github.com/{REPO}'
API = f'https://api.github.com/repos/{REPO}'


def get(route):
    request = Request(API + route, headers={'User-Agent': 'BitterSecurity-Trust/1.0'})
    with urlopen(request, timeout=25) as response:
        return json.load(response)


def pages(route):
    separator = '&' if '?' in route else '?'
    page = 1
    while True:
        batch = get(f'{route}{separator}per_page=100&page={page}')
        yield from batch
        if len(batch) < 100:
            return
        page += 1


def link(path, text):
    return f'<a href="{WEB}/{escape(path, quote=True)}">{escape(text)}</a>'


def issues(label):
    return [int(item['number']) for item in pages('/issues?state=open&labels=' + label)
            if 'pull_request' not in item]


def evidence(assets):
    entries = []
    for asset in assets:
        name = asset['name']
        if name.endswith('.cyclonedx.json') or name.endswith(('checksums.txt', 'digests.txt')):
            digest = asset.get('digest')
            checksum = escape(digest) if digest else '—'
            entries.append(f'<li>{escape(name)}<code>{checksum}</code></li>')
    return entries


def generate():
    release = get('/releases/latest')
    tag = release['tag_name']
    if release['draft'] or release['prerelease'] or not re.fullmatch(r'v?\d+\.\d+\.\d+', tag):
        raise ValueError('Expected a published final release with a numeric version')
    files = evidence(release['assets'])
    alerts = [item for item in pages('/security-advisories?state=published')
              if item['state'] == 'published' and not item.get('withdrawn_at')]
    pending = issues('merged-unreleased')
    regressions = issues('regression')
    timestamp = datetime.now(timezone.utc).strftime('%Y-%m-%d %H:%M UTC')
    template = (ROOT / 'page.html.in').read_text(encoding='utf-8')
    output = {}
    for lang, filename in [('en', 'index.html'), ('ko', 'ko.html')]:
        def t(en, ko):
            return en if lang == 'en' else ko

        def issue_list(numbers):
            return ' · '.join(link(f'issues/{n}', f'#{n}') for n in numbers) or t('No matching labels', '해당 라벨 없음')

        notices = []
        for alert in alerts:
            ident = alert['ghsa_id']
            severity = alert['severity']
            severity_ko = {'critical': '치명적', 'high': '높음', 'moderate': '보통', 'low': '낮음'}
            title = link('security/advisories/' + quote(ident, safe=''), alert.get('cve_id') or ident)
            fixes = []
            for item in alert['vulnerabilities']:
                package = item['package']['name']
                version = item.get('patched_versions') or t('not specified', '명시되지 않음')
                fixes.append(f'<li>{escape(package)} · {t("Patched", "패치 버전")} {escape(version)}</li>')
            notices.append(f'<details><summary>{escape(t(severity.title(), severity_ko.get(severity, severity)))} · '
                           f'{escape(ident)} · {escape(alert["published_at"][:10])}</summary>{title}'
                           f'<ul>{"".join(fixes)}</ul></details>')
        fields = dict(lang=lang, web=WEB, timestamp=timestamp, tag=tag,
                      published=escape(release['published_at'][:10]), pending=issue_list(pending),
                      regressions=issue_list(regressions), pending_count=len(pending), alert_count=len(alerts),
                      alerts=''.join(notices) or t('No active published advisories listed.', '공개된 활성 권고가 없습니다.'),
                      files='<ul class="digests">' + ''.join(files) + '</ul>' if files else t('No matching assets.', '해당 파일 없음.'),
                      count=len(files))
        # Only static editorial copy is translated. Public metadata is escaped separately.
        localized = re.sub(r'\[\[(.*?)\|(.*?)\]\]', lambda m: t(*m.groups()), template)
        output[filename] = Template(localized).substitute(fields)
    for filename, html in output.items():
        path = ROOT / filename
        temp = path.with_suffix('.tmp')
        temp.write_text(html, encoding='utf-8')
        temp.replace(path)
    print(timestamp, tag, len(files), 'integrity records,', len(alerts), 'advisories,', len(pending), 'unreleased issue labels')


if __name__ == '__main__':
    generate()
