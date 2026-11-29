TINYGO ?= tinygo
TARGET ?= bleriot-py32f403
PYOC_TARGET ?= py32f403xb

.PHONY: build test flash

build:
	$(TINYGO) build -target $(TARGET) -size full -o image.elf .

test:
	go test ./...

flash: build
	pyocd flash -t $(PYOC_TARGET) image.elf
