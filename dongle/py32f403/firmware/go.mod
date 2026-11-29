module github.com/burgrp/bleriot/dongle/py32f403/firmware

go 1.25.2

require (
	github.com/burgrp/bleriot/lib v1.11.0
	github.com/burgrp/tinygo-drivers/bb/spi v1.0.0
	github.com/burgrp/tinygo-drivers/pan211x v1.0.0
)

replace github.com/burgrp/bleriot/lib => ../../../lib
