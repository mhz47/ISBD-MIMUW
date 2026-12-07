DOCKER ?= docker
IMAGE ?= isbd-mimuw-db:latest

.PHONY: all lib server docker test test-unit test-integration test-docker

all:
	cargo build --locked --release --lib --bin isbd-server

lib:
	cargo build --locked --release --lib

server:
	cargo build --locked --release --bin isbd-server

docker:
	$(DOCKER) build -f Dockerfile -t $(IMAGE) ../..

test:
	cargo test --locked --lib --test integration

test-unit:
	cargo test --locked --lib

test-integration:
	cargo test --locked --test integration

test-docker: docker
	python3 tests/docker_test.py --docker "$(DOCKER)" --image "$(IMAGE)"
