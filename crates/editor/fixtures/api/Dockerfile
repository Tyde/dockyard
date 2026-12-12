FROM golang:1.23-alpine AS build
WORKDIR /src
COPY go.mod go.sum ./
RUN go mod download
COPY . .
RUN CGO_ENABLED=0 go build -o /out/shop-api ./cmd/api

FROM alpine:3.20
RUN addgroup -S app && adduser -S -G app app
COPY --from=build /out/shop-api /usr/local/bin/shop-api
USER app
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/shop-api"]
