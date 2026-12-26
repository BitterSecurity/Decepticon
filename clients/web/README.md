# Decepticon Web — Engagement Console (Faz 1)

Tarayıcıdan `work_server` metriklerini ve work listesini gösteren arayüz.
Desktop'ın Tauri `invoke()` yerine `fetch` kullanır.

## Çalıştırma

```bash
# 1) work_server'ı başlat (runtime/quantum-agent, --home ve --port ile)
#    stdout'ta {"port":...} yazar; auth token bootstrap secret'ından üretilir.
# 2) Web'i başlat
npm install -w clients/web
VITE_WORK_SERVER_URL=http://127.0.0.1:8420 npm run dev -w clients/web
# http://127.0.0.1:1423 — token alanına work_server token'ını yapıştırıp "Bağlan"a basın
```

Docker: `docker build -t decepticon-web clients/web` → `docker run -p 8080:80 decepticon-web`

## Kapsam

- `GET /v1/metrics` — toplam work ve duruma göre dağılım (kartlar filtre olarak çalışır)
- `GET /v1/works` — work listesi: arama (`/` kısayolu), durum filtresi, sıralama, sayfalama
- `POST /v1/works` — ilk mesajla yeni work (bayt sayacı sunucu limitine göre)
- Otomatik yenileme (5 sn, sekme gizliyken durur, kapatılabilir), bağlantı durumu göstergesi
- Loopback origin'ler için CORS preflight `work_server` tarafında karşılanır

## Notlar

- Token `sessionStorage`'da tutulur; sekme kapanınca silinir.
- Liste sunucu sayfa üst sınırına (100) geldiğinde toplam work sayısı metrikten
  alınır ve arayüz bu kümeyi açıkça belirtir; arama/filtreler gösterilen küme içindedir.
- Durum etiketleri `src/format.ts`'teki tek kaynaktan gelir; bilinmeyen sunucu
  durumları ham değer yerine "Bilinmeyen durum" olarak gösterilir.

Bulgu/token/maliyet metrikleri Faz 2: `work_server`'da bu veriler henüz
store'da yok; ajan/event kaynağı bağlanınca eklenecek.
