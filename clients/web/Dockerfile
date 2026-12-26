FROM node:22-alpine AS build
WORKDIR /app
COPY package.json ./
RUN npm install --no-audit --no-fund
COPY . .
ARG VITE_WORK_SERVER_URL=http://127.0.0.1:8420
ENV VITE_WORK_SERVER_URL=$VITE_WORK_SERVER_URL
RUN npm run build

FROM nginx:1.27-alpine
COPY --from=build /app/dist /usr/share/nginx/html
EXPOSE 80
