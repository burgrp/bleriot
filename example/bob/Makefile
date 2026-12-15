.PHONY: build flash gdb rtt install-pack disassembly new hub

DEV = cargo run -p bob-dev --

build:
	$(DEV) node build --name bob

flash:
	$(DEV) node build --name bob --flash --rtt

disassembly:
	$(DEV) node build --name bob --disassembly

gdb rtt install-pack:
	$(DEV) node $@ --name bob

new:
	$(DEV) node new

hub:
	$(DEV) hub --diagnostics rf
