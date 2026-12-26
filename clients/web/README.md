# Decepticon Web (Faz 1)

Tarayıcıdan `work_server` metriklerini ve work listesini gösteren arayüz.
Desktop'ın Tauri `invoke()` yerine `fetch` kullanır.

## Çalıştırma

```bash
# 1) work_server'ı başlat (runtime/quantum-agent, --home ve --port ile)
#    stdout'ta {"port":...} yazar; auth token bootstrap secret'ından üretilir.
# 2) Web'i başlat
npm install -w clients/web
VITE_WORK_SERVER_URL=http://127.0.0.1:8420 npm run dev -w clients/web
# http://127.0.0.1:1423 — token alanına work_server token'ını gir
```

Docker: `docker build -t decepticon-web clients/web` → `docker run -p 8080:80 decepticon-web`

## Faz 1 kapsamı

- `GET /v1/metrics` — toplam work, duruma göre dağılım, son 10 work
- `GET /v1/works` — work listesi (5 saniyede bir yenilenir)
- `POST /v1/works` — ilk mesajla yeni work

Bulgu/token/maliyet metrikleri Faz 2: `work_server`'da bu veriler henüz
store'da yok; ajan/event kaynağı bağlanınca eklenecek.
