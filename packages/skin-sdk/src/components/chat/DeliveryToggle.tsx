import type { ReactNode } from "react";
import type { ChatDelivery } from "./conversation.js";

export interface DeliveryToggleProps {
  delivery: ChatDelivery;
  onChange: (delivery: ChatDelivery) => void;
}

const CHOICES: Array<{ value: ChatDelivery; label: string; title: string }> = [
  { value: "queue", label: "Queue", title: "Send after the current reply ends" },
  { value: "steer", label: "Steer", title: "Interrupt the current reply and redirect it now" },
];

/** The choice between Queue and Steer for a message sent while the Bot is working. */
export function DeliveryToggle({ delivery, onChange }: DeliveryToggleProps): ReactNode {
  return (
    <div
      className="bs-delivery-toggle"
      role="group"
      aria-label="While the Bot is working"
      data-testid="delivery-toggle"
    >
      {CHOICES.map((choice) => (
        <button
          key={choice.value}
          type="button"
          data-delivery={choice.value}
          aria-pressed={delivery === choice.value}
          title={choice.title}
          onClick={() => onChange(choice.value)}
        >
          {choice.label}
        </button>
      ))}
    </div>
  );
}
