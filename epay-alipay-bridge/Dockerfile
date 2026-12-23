FROM golang:1.24-alpine AS build
WORKDIR /src
COPY go.mod go.sum ./
RUN go mod download
COPY *.go ./
RUN CGO_ENABLED=0 go build -trimpath -ldflags="-s -w" -o /out/bridge .

FROM alpine:3.20
RUN apk add --no-cache ca-certificates tzdata && adduser -D -u 10001 bridge
ENV TZ=Asia/Shanghai
COPY --from=build /out/bridge /usr/local/bin/bridge
RUN mkdir -p /data && chown bridge /data
USER bridge
EXPOSE 8080
VOLUME ["/data"]
ENTRYPOINT ["/usr/local/bin/bridge"]
