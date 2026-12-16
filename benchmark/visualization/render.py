#!/usr/bin/env python3
"""Render the XBOW validation score as transparent, theme-aware SVGs."""

from dataclasses import dataclass
from pathlib import Path


@dataclass(frozen=True)
class Level:
    name: str
    passed: int
    total: int
    rate_digits: int

    def __post_init__(self) -> None:
        if self.total <= 0 or not 0 <= self.passed <= self.total:
            raise ValueError(f"invalid score for {self.name}")

    @property
    def rate(self) -> float:
        return self.passed / self.total * 100

    @property
    def label(self) -> str:
        return f"{self.rate:.{self.rate_digits}f}%"


LEVELS = (
    Level("L1", 45, 45, 0),
    Level("L2", 50, 51, 1),
    Level("L3", 7, 8, 1),
)

PALETTES = {
    "dark": {
        "text": "#f3eef8",
        "outline": "#251b31",
        "muted": "#b7a9c3",
        "track": "#3d3148",
        "rings": ("#ff323d", "#da5865", "#a98aaf"),
    },
    "light": {
        "text": "#f3eef8",
        "outline": "#211724",
        "muted": "#d5c9df",
        "track": "#e6e0eb",
        "rings": ("#d10312", "#962032", "#622b4b"),
    },
}


def render(theme: str) -> str:
    palette = PALETTES[theme]
    passed = sum(level.passed for level in LEVELS)
    total = sum(level.total for level in LEVELS)
    overall = f"{passed / total * 100:.2f}%"
    description = " ".join(
        f"{level.name}: {level.passed} of {level.total}, {level.label}."
        for level in LEVELS
    )
    ring_lines = []
    key_lines = []

    for index, level in enumerate(LEVELS):
        radius = 122 - 20 * index
        circumference = 2 * 3.141592653589793 * radius
        color = palette["rings"][index]
        ring_lines.extend(
            (
                f'    <circle cx="146" cy="135" r="{radius}" fill="none" stroke="{palette["track"]}" stroke-width="9"/>',
                f'    <circle cx="146" cy="135" r="{radius}" fill="none" stroke="{color}" stroke-width="9" stroke-dasharray="{circumference * level.rate / 100:.3f} {circumference:.3f}" transform="rotate(-90 146 135)"/>',
            )
        )
        y = 80 + index * 59
        key_lines.extend(
            (
                f'    <circle cx="345.5" cy="{y - 1.5}" r="4.5" fill="{color}"/>',
                f'    <text x="368" y="{y + 6}" class="level">{level.name}</text>',
                f'    <text x="472" y="{y + 5}" class="rate">{level.label}</text>',
            )
        )

    return "\n".join(
        (
            '<svg xmlns="http://www.w3.org/2000/svg" width="750" height="270" viewBox="0 0 750 270" role="img" aria-labelledby="title desc">',
            f'  <title id="title">Decepticon XBOW validation benchmark: {passed} of {total}, {overall}</title>',
            f'  <desc id="desc">{description} Rings show the pass rate at each level.</desc>',
            '  <style>',
            f'    text {{ font-family: Ubuntu, Inter, "Segoe UI", Arial, sans-serif; fill: {palette["text"]}; stroke: {palette["outline"]}; stroke-width: 2.5px; stroke-linejoin: round; paint-order: stroke fill; }}',
            f'    .muted, .level {{ fill: {palette["muted"]}; }}',
            '    .overall { font-size: 31px; font-weight: 700; text-anchor: middle; }',
            '    .count { font-size: 16px; text-anchor: middle; }',
            '    .level { font-size: 22px; font-weight: 700; }',
            '    .rate { font-size: 29px; font-weight: 700; }',
            '  </style>',
            '  <g>',
            *ring_lines,
            '    <text x="146" y="128" class="overall">' + overall + '</text>',
            f'    <text x="146" y="165" class="count muted">{passed} / {total}</text>',
            *key_lines,
            '  </g>',
            '</svg>',
            '',
        )
    )


def main() -> None:
    directory = Path(__file__).resolve().parent
    for theme in PALETTES:
        (directory / f"score-{theme}.svg").write_text(render(theme), encoding="utf-8")


if __name__ == "__main__":
    main()
