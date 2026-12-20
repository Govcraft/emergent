"""Exercise one long-lived C# handler between two Python primitives."""

import asyncio
import os

from emergent import EmergentSink, EmergentSource, create_message
from typeid import TypeID

# Include a midpoint to check rounding and a non-ASCII order ID.
ORDERS = {"A42": (10000, 825), "B43": (200, 17), "Café": (400, 33)}


async def send() -> None:
    async with await EmergentSource.connect("orders") as source:
        for order_id, (subtotal, _) in ORDERS.items():
            await source.publish_ack(
                create_message("order.placed")
                .payload({"Id": order_id, "SubtotalCents": subtotal})
                .correlated_with(str(TypeID(prefix="cor")))
            )


async def receive() -> None:
    remaining = ORDERS.copy()
    async for event in EmergentSink.messages("receipt", ["order.tax-calculated"]):
        assert event.source == "calculate-tax"
        _, tax = remaining.pop(event.payload["Id"])
        assert event.payload["TaxCents"] == tax
        if not remaining:
            print("Python received all C# results", flush=True)


if __name__ == "__main__":
    asyncio.run(send() if os.environ["EMERGENT_NAME"] == "orders" else receive())
